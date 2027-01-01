//! Commands over game file formats: `inspect`, `textures` and `index`.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use athanor_formats::bounds::{Bound, Polygon};
use athanor_formats::drawable::{Drawable, DrawableDictionary, Lod};
use athanor_formats::fragment::Fragment;
use athanor_formats::map::{MapData, MapTypes};
use athanor_formats::texture::{Texture, TextureDictionary};
use athanor_formats::{Resource, dds};
use athanor_rpf::{EntryKind, Mapping};

use crate::vfs::{self, Ctx};

/// Loads a resource from an archive path, or from a loose `RSC7` file on disk. Returns the
/// resource and the file name (whose extension says how to read it).
pub(crate) fn load(ctx: &Ctx, path: &str) -> Result<(Resource<'static>, String)> {
    let p = Path::new(path);
    if p.is_file() {
        let bytes = std::fs::read(p).with_context(|| format!("reading {path}"))?;
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return Ok((Resource::from_file(&bytes)?, name));
    }
    let split = vfs::split(ctx, path)?;
    let map =
        Mapping::open(&split.disk).with_context(|| format!("opening {}", split.disk.display()))?;
    let disk_name =
        split.disk.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let root = ctx.parse(map.bytes(), &disk_name)?;
    let (arena, e) = vfs::resolve(ctx, root, &split.inner, false)?;
    let a = arena.last().unwrap();
    let EntryKind::Resource { system, graphics, .. } = e.kind else {
        bail!("{path} is not a resource file");
    };
    let data = ctx.read(a, &e, false)?.into_owned();
    let name = a.entry_name(&e).into_owned();
    Ok((Resource::from_pages(Cow::Owned(data), system, graphics), name))
}

fn ext(name: &str) -> String {
    name.rsplit('.').next().unwrap_or("").to_ascii_lowercase()
}

fn tex_line(out: &mut String, t: &Texture) {
    let _ = writeln!(
        out,
        "  {:<40} {:>5}x{:<5} {:<6} mips {:>2}{}",
        t.name(),
        t.width(),
        t.height(),
        t.format().name(),
        t.levels(),
        if t.has_data() { "" } else { "  (reference)" }
    );
}

fn drawable_summary(out: &mut String, d: &Drawable) {
    let (c, r) = d.sphere();
    let bb = d.aabb();
    let _ = writeln!(out, "  sphere ({:.2}, {:.2}, {:.2}) r {:.2}", c[0], c[1], c[2], r);
    let _ = writeln!(
        out,
        "  box ({:.2}, {:.2}, {:.2}) - ({:.2}, {:.2}, {:.2})",
        bb.min[0], bb.min[1], bb.min[2], bb.max[0], bb.max[1], bb.max[2]
    );
    for lod in Lod::ALL {
        if !d.has_lod(lod) {
            continue;
        }
        let (mut models, mut geoms, mut tris, mut verts) = (0, 0, 0, 0);
        for m in d.models(lod) {
            models += 1;
            for g in m.geometries() {
                geoms += 1;
                tris += g.triangle_count();
                verts += g.vertex_count();
            }
        }
        let _ = writeln!(
            out,
            "  lod {:<8} dist {:>7.1}  {models} models, {geoms} geometries, {verts} vertices, {tris} triangles",
            lod.name(),
            d.lod_distance(lod)
        );
    }
    if let Some(sg) = d.shader_group() {
        let _ = writeln!(out, "  shaders {}", sg.len());
        if let Some(td) = sg.texture_dictionary() {
            let _ = writeln!(out, "  embedded textures {}", td.len());
            for t in td.textures() {
                tex_line(out, &t);
            }
        }
    }
    if let Some(s) = d.skeleton() {
        let _ = writeln!(out, "  bones {}", s.bone_count());
    }
}

fn bound_summary(out: &mut String, b: &Bound) {
    let mut leaves = 0;
    let (mut verts, mut tris, mut prims) = (0usize, 0usize, 0usize);
    b.for_each_leaf(|leaf, _| {
        leaves += 1;
        if let Some(g) = leaf.geometry() {
            verts += g.vertex_count();
            for p in g.polygons() {
                match p {
                    Polygon::Triangle { .. } => tris += 1,
                    _ => prims += 1,
                }
            }
        }
    });
    let bb = b.aabb();
    let _ = writeln!(out, "  type {:?}, {leaves} leaf bounds", b.ty());
    let _ = writeln!(
        out,
        "  box ({:.2}, {:.2}, {:.2}) - ({:.2}, {:.2}, {:.2})",
        bb.min[0], bb.min[1], bb.min[2], bb.max[0], bb.max[1], bb.max[2]
    );
    let _ = writeln!(out, "  {verts} vertices, {tris} triangles, {prims} primitives");
}

pub fn inspect(ctx: &Ctx, path: &str) -> Result<()> {
    let (res, name) = load(ctx, path)?;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{name}: resource version {}, {} system + {} graphics bytes",
        res.version,
        res.system().len(),
        res.graphics().len()
    );
    match ext(&name).as_str() {
        "ytd" => {
            let td = TextureDictionary::from_ytd(&res);
            let _ = writeln!(out, "  textures {}", td.len());
            for t in td.textures() {
                tex_line(&mut out, &t);
            }
        }
        "ydr" => drawable_summary(&mut out, &Drawable::from_ydr(&res)),
        "ydd" => {
            let dd = DrawableDictionary::from_ydd(&res);
            let _ = writeln!(out, "  drawables {}", dd.len());
            for (h, d) in dd.entries() {
                let _ = writeln!(out, " {:#010x} {}", h, d.name());
                drawable_summary(&mut out, &d);
            }
        }
        "yft" => {
            let f = Fragment::from_yft(&res);
            let _ = writeln!(out, "  fragment {}", f.name());
            if let Some(d) = f.drawable() {
                drawable_summary(&mut out, &d.drawable());
            }
            if let Some(l) = f.physics_lod(0) {
                let _ = writeln!(
                    out,
                    "  physics children {}, groups {}",
                    l.child_count(),
                    l.group_count()
                );
            }
        }
        "ybn" => bound_summary(&mut out, &Bound::from_ybn(&res)),
        "ymap" => {
            let m = MapData::from_ymap(&res).context("not a CMapData meta")?;
            let s = m.streaming_extents();
            let _ = writeln!(out, "  name {:#010x}  parent {:#010x}", m.name(), m.parent());
            let _ =
                writeln!(out, "  flags {:#x}  content flags {:#x}", m.flags(), m.content_flags());
            let _ = writeln!(
                out,
                "  streaming ({:.1}, {:.1}, {:.1}) - ({:.1}, {:.1}, {:.1})",
                s.min[0], s.min[1], s.min[2], s.max[0], s.max[1], s.max[2]
            );
            let _ = writeln!(
                out,
                "  entities {}, car generators {}, occluders {}, time cycle boxes {}, grass batches {}",
                m.entity_count(),
                m.car_generators().len(),
                m.box_occluders().len(),
                m.time_cycle_modifiers().len(),
                m.grass_batches().len()
            );
            for e in m.entities() {
                let p = e.position();
                let _ = writeln!(
                    out,
                    "  {:#010x} {:<8} ({:.2}, {:.2}, {:.2}) lod {:.0} parent {}",
                    e.archetype(),
                    e.lod_level().name(),
                    p[0],
                    p[1],
                    p[2],
                    e.lod_dist(),
                    e.parent_index()
                );
            }
        }
        "ytyp" => {
            let t = MapTypes::from_ytyp(&res).context("not a CMapTypes meta")?;
            let _ = writeln!(out, "  name {:#010x}", t.name());
            for a in t.archetypes() {
                let _ = writeln!(
                    out,
                    "  {:#010x} {:?} lod {:.0} txd {:#010x} asset type {}",
                    a.name(),
                    a.kind(),
                    a.lod_dist(),
                    a.texture_dictionary(),
                    a.asset_type()
                );
            }
        }
        e => bail!("no reader for .{e} files yet"),
    }
    let mut o = io::stdout().lock();
    o.write_all(out.as_bytes())?;
    Ok(o.flush()?)
}

fn embedded(d: Drawable<'_>) -> Option<TextureDictionary<'_>> {
    d.shader_group().and_then(|s| s.texture_dictionary())
}

/// Writes every texture with pixels in a `.ytd`, `.ydr`, `.ydd` or `.yft` as a `.dds`.
pub fn textures(ctx: &Ctx, path: &str, out_dir: &Path) -> Result<()> {
    let (res, name) = load(ctx, path)?;
    let mut list: Vec<Texture> = Vec::new();
    match ext(&name).as_str() {
        "ytd" => list.extend(TextureDictionary::from_ytd(&res).textures()),
        "ydr" => {
            list.extend(embedded(Drawable::from_ydr(&res)).into_iter().flat_map(|t| t.textures()))
        }
        "ydd" => {
            for (_, d) in DrawableDictionary::from_ydd(&res).entries() {
                list.extend(embedded(d).into_iter().flat_map(|t| t.textures()));
            }
        }
        "yft" => {
            if let Some(d) = Fragment::from_yft(&res).drawable() {
                list.extend(embedded(d.drawable()).into_iter().flat_map(|t| t.textures()));
            }
        }
        e => bail!(".{e} files hold no textures"),
    }
    std::fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    let mut n = 0;
    for t in list.iter().filter(|t| t.has_data()) {
        let file = out_dir.join(format!("{}.dds", t.name()));
        std::fs::write(&file, dds::write(t))
            .with_context(|| format!("writing {}", file.display()))?;
        n += 1;
    }
    if !ctx.quiet {
        eprintln!("{n} textures written to {}", out_dir.display());
    }
    Ok(())
}

/// Opens the whole game and builds the world index, reporting counts and timings.
pub fn index(ctx: &Ctx) -> Result<()> {
    let game = ctx.game_dir()?;
    let keys = ctx.keys()?.clone();
    let t0 = Instant::now();
    let fs = athanor_game::GameFs::open(&game, keys, false)?;
    let t1 = Instant::now();
    let world = athanor_game::WorldIndex::build(&fs);
    let t2 = Instant::now();
    let mut o = io::stdout().lock();
    writeln!(o, "archives    {:>8}  ({} failed)", fs.report.archives, fs.report.failed.len())?;
    writeln!(o, "files       {:>8}  in {:.2?}", fs.report.files, t1 - t0)?;
    writeln!(o, "archetypes  {:>8}", world.archetypes.len())?;
    writeln!(o, "interiors   {:>8}", world.mlo.len())?;
    writeln!(o, "map files   {:>8}  in {:.2?}", world.ymaps.len(), t2 - t1)?;
    let entities: u64 = world.ymaps.iter().map(|y| y.entity_count as u64).sum();
    writeln!(o, "entities    {:>8}", entities)?;
    for (p, e) in &fs.report.failed {
        writeln!(o, "failed: {p}: {e}")?;
    }
    Ok(o.flush()?)
}

/// Lists the collision files active around a place, as the world viewer resolves them.
pub fn collision(ctx: &Ctx, at: [f32; 2], radius: f32, project: Option<&Path>) -> Result<()> {
    use std::sync::Arc;
    let fs = Arc::new(athanor_game::GameFs::open(&ctx.game_dir()?, ctx.keys()?.clone(), false)?);
    let world = Arc::new(athanor_game::WorldIndex::build(&fs));
    let mut s = athanor_world::Streamer::new(athanor_world::Assets::new(fs.clone(), world));
    if let Some(root) = project {
        let mut files = Vec::new();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d)?.flatten() {
                let p = e.path();
                if e.file_type()?.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| {
                    ["ymap", "ytyp", "ybn"].iter().any(|k| x.eq_ignore_ascii_case(k))
                }) {
                    files.push(p);
                }
            }
        }
        files.sort_unstable();
        s.set_project_files(files);
        while s.loading() {
            s.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    let bounds = s.bounds_now();
    let mut found: Vec<_> = bounds
        .iter()
        .filter(|b| (0..2).all(|k| at[k] >= b.min[k] - radius && at[k] <= b.max[k] + radius))
        .filter_map(|b| {
            let f = fs.find(b.name, athanor_game::FileKind::Ybn)?;
            Some((fs.name(f).into_owned(), b.layer, fs.path(f)))
        })
        .collect();
    found.sort_unstable();
    let mut o = io::stdout().lock();
    for (name, layer, path) in &found {
        writeln!(o, "{name:<40} {layer}  {path}")?;
    }
    if !ctx.quiet {
        eprintln!("{} of {} active collision files", found.len(), bounds.len());
    }
    Ok(o.flush()?)
}
