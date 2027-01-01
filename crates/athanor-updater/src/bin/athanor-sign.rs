//! `athanor-sign`: makes the update key and signs releases with it.
//!
//! ```text
//! athanor-sign keygen [--public-key-file PATH] [--force]
//!     Makes a key pair. The private key is encrypted for this Windows user and kept in
//!     %APPDATA%\athanor-release; it is never printed. The public key goes to PATH (default
//!     packaging/update-key.pub).
//! athanor-sign public-key
//!     Prints the public half of the key in use.
//! athanor-sign export
//!     Prints the private key, to back it up in a password manager.
//! athanor-sign import
//!     Reads a private key from standard input and keeps it as keygen does.
//! athanor-sign manifest --version V --notes-url URL --base-url URL [--pub-date T] --output PATH FILE...
//!     Writes latest.json: each file's name, address under base-url, SHA-256 and size.
//! athanor-sign sign FILE [--output PATH]
//!     Signs FILE and writes the signature to PATH (default FILE.sig).
//! athanor-sign verify FILE SIGNATURE PUBLIC_KEY_FILE
//!     Checks a signature against a public key.
//! ```
//!
//! ATHANOR_UPDATE_KEY, when set, is used in place of the kept key. Every failure exits with
//! status 1 and one line on standard error.

use std::io::{IsTerminal as _, Read as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use athanor_updater::{Manifest, ManifestAsset, PublicKey, SecretKey};
use sha2::{Digest as _, Sha256};

const KEY_VAR: &str = "ATHANOR_UPDATE_KEY";
const USAGE: &str = "usage:
  athanor-sign keygen [--public-key-file PATH] [--force]
  athanor-sign public-key
  athanor-sign export
  athanor-sign import
  athanor-sign manifest --version V --notes-url URL --base-url URL [--pub-date T] --output PATH FILE...
  athanor-sign sign FILE [--output PATH]
  athanor-sign verify FILE SIGNATURE PUBLIC_KEY_FILE";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("athanor-sign: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let (command, rest) = args.split_first().ok_or_else(|| USAGE.to_owned())?;
    match command.as_str() {
        "keygen" => keygen(rest),
        "public-key" => {
            println!("{}", secret()?.public_key().to_base64());
            Ok(())
        }
        "export" => {
            println!("{}", secret()?.to_base64());
            Ok(())
        }
        "import" => import(),
        "manifest" => manifest(rest),
        "sign" => sign(rest),
        "verify" => verify(rest),
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            Ok(())
        }
        other => Err(format!("unknown command {other}\n{USAGE}")),
    }
}

/// Splits `--name value` options from positional arguments. Only the names in `known` are
/// accepted as options, and `flags` take no value.
fn parse_options(
    args: &[String],
    known: &[&str],
    flags: &[&str],
) -> Result<(Vec<(String, String)>, Vec<String>), String> {
    let mut options = Vec::new();
    let mut positional = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(name) = arg.strip_prefix("--") {
            if flags.contains(&name) {
                options.push((name.to_owned(), String::new()));
            } else if known.contains(&name) {
                let value = iter.next().ok_or_else(|| format!("--{name} needs a value"))?;
                options.push((name.to_owned(), value.clone()));
            } else {
                return Err(format!("unknown option --{name}\n{USAGE}"));
            }
        } else {
            positional.push(arg.clone());
        }
    }
    Ok((options, positional))
}

fn option<'a>(options: &'a [(String, String)], name: &str) -> Option<&'a str> {
    options.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

fn required<'a>(options: &'a [(String, String)], name: &str) -> Result<&'a str, String> {
    option(options, name).ok_or_else(|| format!("--{name} is required\n{USAGE}"))
}

/// The private key: the variable when it is set, else the one kept for this user.
fn secret() -> Result<SecretKey, String> {
    let (text, from) = match std::env::var(KEY_VAR) {
        Ok(t) => (t, KEY_VAR.to_owned()),
        Err(_) => {
            let path = store::path()?;
            let sealed = std::fs::read(&path).map_err(|_| {
                format!("there is no update key in {}; run athanor-sign keygen", path.display())
            })?;
            let text = String::from_utf8(store::unseal(&sealed)?)
                .map_err(|_| format!("{} is damaged", path.display()))?;
            (text, path.display().to_string())
        }
    };
    SecretKey::parse(&text).map_err(|e| format!("{from} is not a usable key: {e}"))
}

fn keep(secret: &SecretKey) -> Result<PathBuf, String> {
    let path = store::path()?;
    let sealed = store::seal(secret.to_base64().as_bytes())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not make {}: {e}", dir.display()))?;
    }
    write(&path, &sealed)?;
    Ok(path)
}

fn import() -> Result<(), String> {
    if std::io::stdin().is_terminal() {
        eprintln!("Paste the private key, then press Enter:");
    }
    let mut text = String::new();
    std::io::stdin().read_line(&mut text).map_err(|e| e.to_string())?;
    let secret = SecretKey::parse(&text).map_err(|e| e.to_string())?;
    let path = keep(&secret)?;
    eprintln!("Kept in {}. Its public half is:", path.display());
    println!("{}", secret.public_key().to_base64());
    Ok(())
}

/// The kept key, encrypted with the Windows account's own key (DPAPI): only programs running as
/// this user on this machine can read it, and a copy of the file is useless elsewhere.
mod store {
    use std::path::PathBuf;

    pub fn path() -> Result<PathBuf, String> {
        std::env::var_os("APPDATA")
            .map(|d| PathBuf::from(d).join("athanor-release").join("update-key.bin"))
            .ok_or_else(|| "APPDATA is not set".into())
    }

    #[cfg(windows)]
    fn crypt(data: &[u8], seal: bool) -> Result<Vec<u8>, String> {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        };
        let input =
            CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        let ui = CRYPTPROTECT_UI_FORBIDDEN;
        // SAFETY: `input` describes `data`, which the calls only read; `out` receives a buffer
        // that is copied and then freed.
        unsafe {
            let ok = if seal {
                CryptProtectData(&input, null(), null(), null(), null(), ui, &mut out)
            } else {
                CryptUnprotectData(&input, null_mut(), null(), null(), null(), ui, &mut out)
            };
            if ok == 0 {
                let e = std::io::Error::last_os_error();
                return Err(format!("Windows could not protect or read the key: {e}"));
            }
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(out.pbData.cast());
            Ok(bytes)
        }
    }

    #[cfg(not(windows))]
    fn crypt(_: &[u8], _: bool) -> Result<Vec<u8>, String> {
        Err("keeping the key needs Windows; set ATHANOR_UPDATE_KEY instead".into())
    }

    pub fn seal(data: &[u8]) -> Result<Vec<u8>, String> {
        crypt(data, true)
    }

    pub fn unseal(data: &[u8]) -> Result<Vec<u8>, String> {
        crypt(data, false)
    }
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("could not write {}: {e}", path.display()))
}

fn keygen(args: &[String]) -> Result<(), String> {
    let (options, positional) = parse_options(args, &["public-key-file"], &["force"])?;
    if !positional.is_empty() {
        return Err(format!("keygen takes no file arguments\n{USAGE}"));
    }
    let public_path =
        PathBuf::from(option(&options, "public-key-file").unwrap_or("packaging/update-key.pub"));
    if option(&options, "force").is_none()
        && std::fs::read_to_string(&public_path).is_ok_and(|text| !text.trim().is_empty())
    {
        return Err(format!(
            "{} already holds a key; every installed copy trusts only that key, so replacing it \
             would stop them updating. Pass --force if that is what you want.",
            public_path.display()
        ));
    }
    if option(&options, "force").is_none() && store::path()?.exists() {
        return Err(format!(
            "{} already holds a private key; athanor-sign public-key prints its public half. \
             Pass --force to replace it.",
            store::path()?.display()
        ));
    }
    let secret = SecretKey::generate().map_err(|e| e.to_string())?;
    let kept = keep(&secret)?;
    write(&public_path, format!("{}\n", secret.public_key().to_base64()).as_bytes())?;
    eprintln!(
        "The private key is kept in {}, encrypted for this Windows user.\n\
         The public key is in {}; commit that file.",
        kept.display(),
        public_path.display()
    );
    Ok(())
}

fn manifest(args: &[String]) -> Result<(), String> {
    let (options, files) =
        parse_options(args, &["version", "notes-url", "base-url", "pub-date", "output"], &[])?;
    let version = required(&options, "version")?.trim_start_matches('v');
    let notes_url = required(&options, "notes-url")?;
    let base_url = required(&options, "base-url")?.trim_end_matches('/');
    let output = PathBuf::from(required(&options, "output")?);
    if files.is_empty() {
        return Err(format!("manifest needs at least one package file\n{USAGE}"));
    }
    let pub_date = match option(&options, "pub-date") {
        Some(date) => date.to_owned(),
        None => now_rfc3339(),
    };
    let mut assets = Vec::with_capacity(files.len());
    for file in &files {
        let path = Path::new(file);
        let name = path
            .file_name()
            .ok_or_else(|| format!("{file} has no file name"))?
            .to_string_lossy()
            .into_owned();
        let (size, sha256) = hash_file(path)?;
        assets.push(ManifestAsset { url: format!("{base_url}/{name}"), name, sha256, size });
    }
    assets.sort_by(|a, b| a.name.cmp(&b.name));
    let manifest =
        Manifest { version: version.to_owned(), pub_date, notes_url: notes_url.to_owned(), assets };
    let json = manifest.to_json().map_err(|e| e.to_string())?;
    // Parse what was written with the app's own checks, so a bad release fails here.
    Manifest::parse(&json).map_err(|e| e.to_string())?;
    write(&output, &json)?;
    eprintln!(
        "Wrote {} for {} with {} packages",
        output.display(),
        manifest.version,
        manifest.assets.len()
    );
    Ok(())
}

fn hash_file(path: &Path) -> Result<(u64, String), String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut size = 0u64;
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        size += n as u64;
    }
    let sha256 = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((size, sha256))
}

fn sign(args: &[String]) -> Result<(), String> {
    let (options, files) = parse_options(args, &["output"], &[])?;
    let [file] = files.as_slice() else {
        return Err(format!("sign takes exactly one file\n{USAGE}"));
    };
    let path = Path::new(file);
    let output = option(&options, "output")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("{file}.sig")));
    let secret = secret()?;
    let signature = secret.sign(&read(path)?);
    write(&output, format!("{signature}\n").as_bytes())?;
    eprintln!("Signed {} into {}", path.display(), output.display());
    Ok(())
}

fn verify(args: &[String]) -> Result<(), String> {
    let [file, signature, key_file] = args else {
        return Err(format!("verify takes FILE SIGNATURE PUBLIC_KEY_FILE\n{USAGE}"));
    };
    let key_text = String::from_utf8(read(Path::new(key_file))?)
        .map_err(|_| format!("{key_file} is not text"))?;
    if key_text.trim().is_empty() {
        return Err(format!("{key_file} is empty; run athanor-sign keygen first"));
    }
    let key = PublicKey::parse(&key_text).map_err(|e| format!("{key_file}: {e}"))?;
    let message = read(Path::new(file))?;
    let signature_text = String::from_utf8(read(Path::new(signature))?)
        .map_err(|_| format!("{signature} is not text"))?;
    key.verify(&message, &signature_text).map_err(|e| format!("{file}: {e}"))?;
    eprintln!("{file} is signed by the key in {key_file}");
    Ok(())
}

/// The current time as `YYYY-MM-DDTHH:MM:SSZ`, without a date library.
fn now_rfc3339() -> String {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format_rfc3339(seconds)
}

fn format_rfc3339(unix_seconds: u64) -> String {
    let days = unix_seconds / 86_400;
    let rem = unix_seconds % 86_400;
    let (hour, minute, second) = (rem / 3600, rem % 3600 / 60, rem % 60);
    // Civil date from days since 1970-01-01, after Howard Hinnant's algorithm.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates() {
        assert_eq!(format_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_rfc3339(1_793_880_000), "2026-11-05T12:00:00Z");
    }

    #[test]
    fn parses_options_and_files() {
        let args: Vec<String> = ["--version", "0.1.0", "a.deb", "--output", "out", "b.rpm"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (options, files) = parse_options(&args, &["version", "output"], &[]).unwrap();
        assert_eq!(option(&options, "version"), Some("0.1.0"));
        assert_eq!(option(&options, "output"), Some("out"));
        assert_eq!(files, ["a.deb", "b.rpm"]);
        assert!(parse_options(&args, &["version"], &[]).is_err());
        assert!(parse_options(&["--version".to_string()], &["version"], &[]).is_err());
    }

    #[test]
    fn signs_and_verifies_a_file_end_to_end() {
        let dir = std::env::temp_dir().join(format!("athanor-sign-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let secret = SecretKey::from_seed([9; 32]);
        let key_file = dir.join("update-key.pub");
        std::fs::write(&key_file, format!("{}\n", secret.public_key().to_base64())).unwrap();
        let package = dir.join("athanor_0.3.0_amd64.deb");
        std::fs::write(&package, b"package bytes").unwrap();
        let manifest_path = dir.join("latest.json");

        let s = |p: &Path| p.to_string_lossy().into_owned();
        manifest(&[
            "--version".into(),
            "v0.3.0".into(),
            "--notes-url".into(),
            "https://github.com/khaodius/athanor/releases/tag/v0.3.0".into(),
            "--base-url".into(),
            "https://github.com/khaodius/athanor/releases/download/v0.3.0/".into(),
            "--pub-date".into(),
            "2026-11-09T12:00:00Z".into(),
            "--output".into(),
            s(&manifest_path),
            s(&package),
        ])
        .unwrap();
        let parsed = Manifest::parse(&std::fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(parsed.version, "0.3.0");
        assert_eq!(parsed.assets[0].size, 13);
        assert_eq!(
            parsed.assets[0].url,
            "https://github.com/khaodius/athanor/releases/download/v0.3.0/athanor_0.3.0_amd64.deb"
        );

        let signature_path = dir.join("latest.json.sig");
        let signature = secret.sign(&std::fs::read(&manifest_path).unwrap());
        std::fs::write(&signature_path, format!("{signature}\n")).unwrap();
        verify(&[s(&manifest_path), s(&signature_path), s(&key_file)]).unwrap();

        // A manifest changed after signing fails.
        let mut bytes = std::fs::read(&manifest_path).unwrap();
        bytes[2] ^= 1;
        std::fs::write(&manifest_path, bytes).unwrap();
        assert!(verify(&[s(&manifest_path), s(&signature_path), s(&key_file)]).is_err());

        // An empty key file is a clear error, not a pass.
        std::fs::write(&key_file, "").unwrap();
        let err = verify(&[s(&manifest_path), s(&signature_path), s(&key_file)]).unwrap_err();
        assert!(err.contains("empty"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_refuses_a_package_from_another_version() {
        let dir = std::env::temp_dir().join(format!("athanor-sign-test-v-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let package = dir.join("athanor_0.2.0_amd64.deb");
        std::fs::write(&package, b"x").unwrap();
        let err = manifest(&[
            "--version".into(),
            "0.3.0".into(),
            "--notes-url".into(),
            "https://example.com/notes".into(),
            "--base-url".into(),
            "https://example.com/dl".into(),
            "--output".into(),
            dir.join("latest.json").to_string_lossy().into_owned(),
            package.to_string_lossy().into_owned(),
        ])
        .unwrap_err();
        assert!(err.contains("0.3.0"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
