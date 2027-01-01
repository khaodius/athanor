//! HTTPS over WinHTTP: the system's TLS, certificates and proxy settings, and no runtime of our
//! own. Calls block, so they belong on a background thread.
//!
//! Redirects are followed here rather than by WinHTTP, so that a credential sent to
//! `api.github.com` never goes along to the storage host it points at.

use crate::{Error, Result};

const REDIRECTS: usize = 6;

/// A URL split into what WinHTTP takes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Url<'a> {
    pub secure: bool,
    pub host: &'a str,
    pub port: u16,
    pub path: &'a str,
}

/// Splits an `https` URL. Plain `http` is for a test server on this machine only.
pub(crate) fn split(url: &str) -> Result<Url<'_>> {
    let bad = || Error::Network(format!("{url} is not an https address"));
    let (secure, rest) = match url.split_once("://").ok_or_else(bad)? {
        ("https", r) => (true, r),
        ("http", r) => (false, r),
        _ => return Err(bad()),
    };
    let (authority, path) = rest.find('/').map_or((rest, "/"), |i| rest.split_at(i));
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| bad())?),
        None => (authority, if secure { 443 } else { 80 }),
    };
    if host.is_empty() || host.contains('@') || (!secure && host != "127.0.0.1") {
        return Err(bad());
    }
    Ok(Url { secure, host, port, path })
}

/// The absolute form of a `Location` header received from `from`.
fn join(from: &str, location: &str) -> Result<String> {
    if location.contains("://") {
        return Ok(location.to_owned());
    }
    let u = split(from)?;
    if !location.starts_with('/') {
        return Err(Error::Network(format!("{from} redirects to {location}")));
    }
    let scheme = if u.secure { "https" } else { "http" };
    Ok(format!("{scheme}://{}:{}{location}", u.host, u.port))
}

/// Gets `url`, handing the body to `sink` as it arrives, and returns the status. `sink` sees only
/// the body of a 200. `token` goes to the first host only.
pub(crate) fn get(
    agent: &str,
    url: &str,
    accept: &str,
    token: Option<&str>,
    sink: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<u32> {
    let mut at = url.to_owned();
    let mut token = token;
    for _ in 0..REDIRECTS {
        let (status, location) = imp::request(agent, &split(&at)?, accept, token, sink)?;
        match (status, location) {
            (301 | 302 | 303 | 307 | 308, Some(to)) => {
                let to = join(&at, &to)?;
                let (old, new) = (split(&at)?, split(&to)?);
                if old.secure && !new.secure {
                    return Err(Error::Network(format!("{at} redirects to an open address")));
                }
                if (old.host, old.port) != (new.host, new.port) {
                    token = None;
                }
                at = to;
            }
            (status, _) => return Ok(status),
        }
    }
    Err(Error::Network(format!("{url} redirects too many times")))
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Networking::WinHttp::*;

    use super::Url;
    use crate::{Error, Result};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    struct Handle(*mut c_void);

    impl Handle {
        fn new(h: *mut c_void, what: &str) -> Result<Self> {
            if h.is_null() { Err(last(what)) } else { Ok(Self(h)) }
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: an open handle, closed once.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }

    fn last(what: &str) -> Error {
        // SAFETY: reads this thread's last error.
        let code = unsafe { GetLastError() };
        let why = match code {
            ERROR_WINHTTP_NAME_NOT_RESOLVED => "its name could not be resolved",
            ERROR_WINHTTP_CANNOT_CONNECT => "it did not accept the connection",
            ERROR_WINHTTP_TIMEOUT => "it did not answer in time",
            ERROR_WINHTTP_CONNECTION_ERROR => "the connection was cut",
            ERROR_WINHTTP_SECURE_FAILURE => "its certificate was not accepted",
            _ => return Error::Network(format!("{what}: error {code}")),
        };
        Error::Network(format!("{what}: {why}"))
    }

    fn check(ok: i32, what: &str) -> Result<()> {
        if ok == 0 { Err(last(what)) } else { Ok(()) }
    }

    pub(super) fn request(
        agent: &str,
        url: &Url<'_>,
        accept: &str,
        token: Option<&str>,
        sink: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<(u32, Option<String>)> {
        let host = url.host;
        // SAFETY: every string is nul-terminated and outlives its call, every handle is open and
        // closed after the ones made from it, and each buffer's size is passed with it.
        unsafe {
            let session = Handle::new(
                WinHttpOpen(
                    wide(agent).as_ptr(),
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    null(),
                    null(),
                    0,
                ),
                "WinHTTP did not start",
            )?;
            WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 60_000);
            let connection =
                Handle::new(WinHttpConnect(session.0, wide(host).as_ptr(), url.port, 0), host)?;
            let request = Handle::new(
                WinHttpOpenRequest(
                    connection.0,
                    wide("GET").as_ptr(),
                    wide(url.path).as_ptr(),
                    null(),
                    null(),
                    null(),
                    // The path is already escaped; signed storage addresses must stay as given.
                    WINHTTP_FLAG_ESCAPE_DISABLE | if url.secure { WINHTTP_FLAG_SECURE } else { 0 },
                ),
                host,
            )?;
            let off = WINHTTP_DISABLE_REDIRECTS;
            check(
                WinHttpSetOption(
                    request.0,
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    (&raw const off).cast(),
                    size_of::<u32>() as u32,
                ),
                host,
            )?;
            let mut headers = format!("Accept: {accept}\r\n");
            if let Some(t) = token {
                headers.push_str(&format!("Authorization: Bearer {t}\r\n"));
            }
            let headers = wide(&headers);
            check(
                WinHttpSendRequest(
                    request.0,
                    headers.as_ptr(),
                    headers.len() as u32 - 1,
                    null(),
                    0,
                    0,
                    0,
                ),
                host,
            )?;
            check(WinHttpReceiveResponse(request.0, null_mut()), host)?;
            let (mut status, mut size) = (0u32, size_of::<u32>() as u32);
            check(
                WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    null(),
                    (&raw mut status).cast(),
                    &mut size,
                    null_mut(),
                ),
                host,
            )?;
            if status != 200 {
                // Signed storage addresses run to a kilobyte or two.
                let mut text = vec![0u16; 8192];
                let mut size = (text.len() * 2) as u32;
                let found = WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_LOCATION,
                    null(),
                    text.as_mut_ptr().cast(),
                    &mut size,
                    null_mut(),
                ) != 0;
                let to = found.then(|| String::from_utf16_lossy(&text[..size as usize / 2]));
                return Ok((status, to));
            }
            let mut buffer = vec![0u8; 1 << 16];
            loop {
                let mut read = 0u32;
                check(
                    WinHttpReadData(
                        request.0,
                        buffer.as_mut_ptr().cast(),
                        buffer.len() as u32,
                        &mut read,
                    ),
                    host,
                )?;
                if read == 0 {
                    return Ok((200, None));
                }
                sink(&buffer[..read as usize])?;
            }
        }
    }
}

/// Nothing off Windows is updated; this keeps the crate's tests running there.
#[cfg(not(windows))]
mod imp {
    use super::Url;
    use crate::{Error, Result};

    pub(super) fn request(
        _agent: &str,
        url: &Url<'_>,
        _accept: &str,
        _token: Option<&str>,
        _sink: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<(u32, Option<String>)> {
        Err(Error::Network(format!("{}{} needs Windows", url.host, url.path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_addresses() {
        let u = split("https://api.github.com/repos/a/b?x=1").unwrap();
        assert_eq!(
            (u.secure, u.host, u.port, u.path),
            (true, "api.github.com", 443, "/repos/a/b?x=1")
        );
        assert_eq!(split("https://a.b").unwrap().path, "/");
        assert_eq!(split("http://127.0.0.1:81/x").unwrap().port, 81);
        for bad in [
            "http://a.b/x",
            "ftp://a.b/",
            "a.b/x",
            "https:///x",
            "https://u@a.b/",
            "https://a.b:x/",
        ] {
            assert!(split(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn joins_redirects() {
        assert_eq!(join("https://a.b/x", "/y").unwrap(), "https://a.b:443/y");
        assert_eq!(join("https://a.b/x", "https://c.d/y").unwrap(), "https://c.d/y");
        assert!(join("https://a.b/x", "y").is_err());
    }
}
