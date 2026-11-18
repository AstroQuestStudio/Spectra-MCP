//! Régression visuelle à coût quasi nul.
//!
//! Principe : on ne compare pas des images pixel à pixel (bruit d'antialiasing, coût
//! en jetons) mais une empreinte : l'écran réduit à 640 px de large, découpé en
//! cellules de 10 px dont on garde la couleur moyenne. La comparaison est une
//! boucle sur ~1 800 cellules ; le résultat est un texte court. L'image n'est
//! renvoyée QUE s'il y a un écart, recadrée sur la zone qui a changé (avant | après).

use anyhow::{bail, Context, Result};
use chromiumoxide::page::Page;
use image::{Rgb, RgbImage};
use std::path::{Path, PathBuf};

pub const WIDTH: u32 = 640;
pub const CELL: u32 = 10;

#[derive(Debug, Clone, PartialEq)]
pub struct Grid {
    pub cols: u32,
    pub rows: u32,
    pub cells: Vec<[u8; 3]>,
}

pub fn grid_of(img: &RgbImage) -> Grid {
    let cols = img.width().div_ceil(CELL);
    let rows = img.height().div_ceil(CELL);
    let mut cells = Vec::with_capacity((cols * rows) as usize);
    for cy in 0..rows {
        for cx in 0..cols {
            let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
            for y in (cy * CELL)..((cy + 1) * CELL).min(img.height()) {
                for x in (cx * CELL)..((cx + 1) * CELL).min(img.width()) {
                    let p = img.get_pixel(x, y).0;
                    r += p[0] as u64;
                    g += p[1] as u64;
                    b += p[2] as u64;
                    n += 1;
                }
            }
            let n = n.max(1);
            cells.push([(r / n) as u8, (g / n) as u8, (b / n) as u8]);
        }
    }
    Grid { cols, rows, cells }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Region {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    pub n: u32,
}

#[derive(Debug)]
pub struct Diff {
    pub changed: u32,
    pub total: u32,
    pub regions: Vec<Region>,
}

fn dist(a: [u8; 3], b: [u8; 3]) -> f64 {
    let d = |i: usize| (a[i] as f64 - b[i] as f64).powi(2);
    (d(0) + d(1) + d(2)).sqrt()
}

/// Cellules différentes (distance couleur > `tol`, hors masque), regroupées en
/// régions connexes ; les régions de moins de `min_cells` cellules sont ignorées
/// (poussière d'antialiasing).
pub fn compare(a: &Grid, b: &Grid, tol: f64, mask: &[bool], min_cells: u32) -> Diff {
    let cols = a.cols.min(b.cols);
    let rows = a.rows.min(b.rows);
    let mut changed = vec![false; (cols * rows) as usize];
    for y in 0..rows {
        for x in 0..cols {
            let ia = (y * a.cols + x) as usize;
            let ib = (y * b.cols + x) as usize;
            let im = (y * cols + x) as usize;
            if mask.get(im).copied().unwrap_or(false) {
                continue;
            }
            if dist(a.cells[ia], b.cells[ib]) > tol {
                changed[im] = true;
            }
        }
    }
    // composantes connexes (8 voisins)
    let mut seen = vec![false; changed.len()];
    let mut regions = Vec::new();
    for y in 0..rows {
        for x in 0..cols {
            let i = (y * cols + x) as usize;
            if !changed[i] || seen[i] {
                continue;
            }
            let mut stack = vec![(x, y)];
            seen[i] = true;
            let mut r = Region { x0: x, y0: y, x1: x, y1: y, n: 0 };
            while let Some((cx, cy)) = stack.pop() {
                r.n += 1;
                r.x0 = r.x0.min(cx);
                r.y0 = r.y0.min(cy);
                r.x1 = r.x1.max(cx);
                r.y1 = r.y1.max(cy);
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        let (nx, ny) = (cx as i32 + dx, cy as i32 + dy);
                        if nx < 0 || ny < 0 || nx >= cols as i32 || ny >= rows as i32 {
                            continue;
                        }
                        let j = (ny as u32 * cols + nx as u32) as usize;
                        if changed[j] && !seen[j] {
                            seen[j] = true;
                            stack.push((nx as u32, ny as u32));
                        }
                    }
                }
            }
            if r.n >= min_cells {
                regions.push(r);
            }
        }
    }
    regions.sort_by(|a, b| b.n.cmp(&a.n));
    let total = (cols * rows).max(1);
    let changed_n: u32 = regions.iter().map(|r| r.n).sum();
    Diff { changed: changed_n, total, regions }
}

/// Image « avant | après » recadrée sur une zone (en pixels de l'image réduite).
pub fn side_by_side(before: &RgbImage, after: &RgbImage, x0: u32, y0: u32, x1: u32, y1: u32) -> RgbImage {
    let pad = 2 * CELL;
    let crop = |img: &RgbImage| {
        let x = x0.saturating_sub(pad).min(img.width().saturating_sub(1));
        let y = y0.saturating_sub(pad).min(img.height().saturating_sub(1));
        let w = (x1 + pad).min(img.width()).saturating_sub(x).max(1);
        let h = (y1 + pad).min(img.height()).saturating_sub(y).max(1);
        image::imageops::crop_imm(img, x, y, w, h).to_image()
    };
    let (a, b) = (crop(before), crop(after));
    let h = a.height().max(b.height());
    let mut out = RgbImage::from_pixel(a.width() + b.width() + 6, h, Rgb([200, 0, 80]));
    image::imageops::overlay(&mut out, &a, 0, 0);
    image::imageops::overlay(&mut out, &b, (a.width() + 6) as i64, 0);
    out
}

fn dir_for(project_dir: &str) -> PathBuf {
    PathBuf::from(project_dir).join(".spectra").join("visual")
}

fn safe_name(name: &str) -> String {
    name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

async fn capture(page: &Page, r#ref: Option<&str>, full_page: bool) -> Result<RgbImage> {
    // PNG sans perte à 640 px : l'empreinte ne doit pas dépendre d'une compression JPEG.
    let shot = crate::actions::screenshot(page, r#ref, full_page, WIDTH, 90, true).await?;
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, shot.b64)?;
    Ok(image::load_from_memory(&bytes).context("capture illisible")?.to_rgb8())
}

pub struct VisualOpts<'a> {
    pub project_dir: &'a str,
    pub name: &'a str,
    pub r#ref: Option<&'a str>,
    pub full_page: bool,
    pub tolerance: f64,
    pub ignore_refs: Vec<String>,
}

pub struct VisualResult {
    pub text: String,
    /// Image JPEG (avant | après) de la zone modifiée, s'il y a un écart.
    pub jpeg: Option<Vec<u8>>,
    pub identical: bool,
}

pub async fn baseline(page: &Page, o: &VisualOpts<'_>) -> Result<String> {
    let img = capture(page, o.r#ref, o.full_page).await?;
    let dir = dir_for(o.project_dir);
    std::fs::create_dir_all(&dir)?;
    // les captures peuvent montrer des données : jamais versionnées par défaut
    let gi = dir.join(".gitignore");
    if !gi.exists() {
        std::fs::write(&gi, "*\n")?;
    }
    let path = dir.join(format!("{}.png", safe_name(o.name)));
    img.save(&path).with_context(|| format!("écriture de {}", path.display()))?;
    Ok(format!("ok référence « {} » enregistrée ({}×{})", o.name, img.width(), img.height()))
}

/// Rectangles (px CSS du viewport) à ignorer : éléments `[data-spectra-ignore]` et refs données.
async fn mask_rects(page: &Page, ignore_refs: &[String]) -> Vec<[f64; 4]> {
    let mut out: Vec<[f64; 4]> = Vec::new();
    if let Ok(v) = page
        .evaluate("JSON.stringify([...document.querySelectorAll('[data-spectra-ignore]')].map(e=>{const r=e.getBoundingClientRect();return [r.x,r.y,r.width,r.height]}))")
        .await
    {
        if let Some(s) = v.into_value::<String>().ok() {
            if let Ok(list) = serde_json::from_str::<Vec<[f64; 4]>>(&s) {
                out.extend(list);
            }
        }
    }
    for r in ignore_refs {
        if let Ok(id) = crate::resolve_ref(page, r).await {
            use chromiumoxide::cdp::browser_protocol::dom::{BackendNodeId, GetBoxModelParams};
            if let Ok(bm) = page.execute(GetBoxModelParams::builder().backend_node_id(BackendNodeId::new(id)).build()).await {
                let q = bm.result.model.border.inner();
                let (x, y) = (q[0].min(q[2]).min(q[4]).min(q[6]), q[1].min(q[3]).min(q[5]).min(q[7]));
                let (x2, y2) = (q[0].max(q[2]).max(q[4]).max(q[6]), q[1].max(q[3]).max(q[5]).max(q[7]));
                out.push([x, y, x2 - x, y2 - y]);
            }
        }
    }
    out
}

pub async fn compare_with_baseline(page: &Page, o: &VisualOpts<'_>) -> Result<VisualResult> {
    let path = dir_for(o.project_dir).join(format!("{}.png", safe_name(o.name)));
    if !path.exists() {
        bail!("pas de référence « {} » : fais d'abord action=baseline", o.name);
    }
    let before = image::open(&path).context("référence illisible")?.to_rgb8();
    let after = capture(page, o.r#ref, o.full_page).await?;
    let (gb, ga) = (grid_of(&before), grid_of(&after));

    // masque (uniquement vue/page, pas pour un élément isolé)
    let cols = gb.cols.min(ga.cols);
    let rows = gb.rows.min(ga.rows);
    let mut mask = vec![false; (cols * rows) as usize];
    if o.r#ref.is_none() {
        let vw: f64 = page
            .evaluate("window.innerWidth")
            .await
            .ok()
            .and_then(|v| v.into_value().ok())
            .unwrap_or(1280.0);
        let scale = WIDTH as f64 / vw.max(1.0);
        let scroll_y: f64 = if o.full_page { page.evaluate("window.scrollY").await.ok().and_then(|v| v.into_value().ok()).unwrap_or(0.0) } else { 0.0 };
        for [x, y, w, h] in mask_rects(page, &o.ignore_refs).await {
            let (px0, py0) = ((x * scale / CELL as f64).floor().max(0.0) as u32, ((y + scroll_y) * scale / CELL as f64).floor().max(0.0) as u32);
            let (px1, py1) = (((x + w) * scale / CELL as f64).ceil() as u32, (((y + h + scroll_y) * scale) / CELL as f64).ceil() as u32);
            for cy in py0..py1.min(rows) {
                for cx in px0..px1.min(cols) {
                    mask[(cy * cols + cx) as usize] = true;
                }
            }
        }
    }

    let diff = compare(&gb, &ga, o.tolerance, &mask, 2);
    let size_note = if before.dimensions() != after.dimensions() {
        format!(" (dimensions {}×{} → {}×{})", before.width(), before.height(), after.width(), after.height())
    } else {
        String::new()
    };
    if diff.regions.is_empty() {
        return Ok(VisualResult {
            text: format!("= identique « {} »{size_note} ({} cellules comparées)", o.name, diff.total),
            jpeg: None,
            identical: before.dimensions() == after.dimensions(),
        });
    }

    let pct = 100.0 * diff.changed as f64 / diff.total as f64;
    let mut text = format!("≠ « {} » : {} zone(s) modifiée(s), {pct:.1} % de la surface{size_note}", o.name, diff.regions.len());
    let (iw, ih) = (after.width() as f64, after.height() as f64);
    // vue : coordonnées en px CSS du viewport pour retrouver l'élément sous la zone
    let vw: f64 = page.evaluate("window.innerWidth").await.ok().and_then(|v| v.into_value().ok()).unwrap_or(1280.0);
    let target = page.target_id().inner().to_string();
    let mut refs = crate::refs::take(&target).await;
    let nodes = if o.r#ref.is_none() && !o.full_page { crate::snapshot::fetch_nodes(page).await.ok() } else { None };
    for (k, r) in diff.regions.iter().take(4).enumerate() {
        let (x0, y0) = (r.x0 * CELL, r.y0 * CELL);
        let (x1, y1) = (((r.x1 + 1) * CELL).min(after.width()), ((r.y1 + 1) * CELL).min(after.height()));
        let mut line = format!(
            "\n  {}) x {:.0} % y {:.0} % · {:.0}×{:.0} % ({} cellules)",
            k + 1,
            100.0 * x0 as f64 / iw,
            100.0 * y0 as f64 / ih,
            100.0 * (x1 - x0) as f64 / iw,
            100.0 * (y1 - y0) as f64 / ih,
            r.n
        );
        if let Some(nodes) = &nodes {
            let css = vw / WIDTH as f64;
            let (cx, cy) = (((x0 + x1) as f64 / 2.0) * css, ((y0 + y1) as f64 / 2.0) * css);
            if let Some(bid) = crate::snapshot::backend_of_expr(page, &format!("document.elementFromPoint({cx:.0},{cy:.0})")).await {
                if let Some(d) = crate::lens::describe(nodes, &mut refs, bid) {
                    line.push_str(&format!(" près de {d}"));
                }
            }
        }
        text.push_str(&line);
    }
    crate::refs::put(&target, refs).await;
    if diff.regions.len() > 4 {
        text.push_str(&format!("\n  … +{} autres zones", diff.regions.len() - 4));
    }

    // image avant | après sur l'union des zones
    let (mut ux0, mut uy0, mut ux1, mut uy1) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for r in &diff.regions {
        ux0 = ux0.min(r.x0 * CELL);
        uy0 = uy0.min(r.y0 * CELL);
        ux1 = ux1.max((r.x1 + 1) * CELL);
        uy1 = uy1.max((r.y1 + 1) * CELL);
    }
    let sbs = side_by_side(&before, &after, ux0, uy0, ux1, uy1);
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 70).encode_image(&sbs)?;
    Ok(VisualResult { text, jpeg: Some(buf), identical: false })
}

pub fn list(project_dir: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir_for(project_dir))
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().to_string()).filter(|_| e.path().extension().map_or(false, |x| x == "png")))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[allow(dead_code)]
fn _unused(_: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, c: [u8; 3]) -> RgbImage {
        RgbImage::from_pixel(w, h, Rgb(c))
    }

    #[test]
    fn images_identiques() {
        let a = grid_of(&solid(100, 60, [10, 20, 30]));
        let d = compare(&a, &a.clone(), 18.0, &[], 2);
        assert!(d.regions.is_empty());
    }

    #[test]
    fn un_bloc_change_est_localise() {
        let a = solid(200, 100, [255, 255, 255]);
        let mut b = a.clone();
        for y in 20..50 {
            for x in 40..90 {
                b.put_pixel(x, y, Rgb([0, 0, 0]));
            }
        }
        let d = compare(&grid_of(&a), &grid_of(&b), 18.0, &[], 2);
        assert_eq!(d.regions.len(), 1);
        let r = &d.regions[0];
        assert_eq!((r.x0, r.y0, r.x1, r.y1), (4, 2, 8, 4));
    }

    #[test]
    fn le_bruit_et_les_zones_masquees_sont_ignores() {
        let a = solid(200, 100, [100, 100, 100]);
        let mut noisy = a.clone();
        noisy.put_pixel(5, 5, Rgb([110, 100, 100])); // 1 pixel, quasi rien
        assert!(compare(&grid_of(&a), &grid_of(&noisy), 18.0, &[], 2).regions.is_empty());
        let mut b = a.clone();
        for y in 0..30 {
            for x in 0..30 {
                b.put_pixel(x, y, Rgb([255, 0, 0]));
            }
        }
        let (ga, gb) = (grid_of(&a), grid_of(&b));
        assert_eq!(compare(&ga, &gb, 18.0, &[], 2).regions.len(), 1);
        let mut mask = vec![false; (ga.cols * ga.rows) as usize];
        for y in 0..3 {
            for x in 0..3 {
                mask[(y * ga.cols + x) as usize] = true;
            }
        }
        assert!(compare(&ga, &gb, 18.0, &mask, 2).regions.is_empty());
    }

    #[test]
    fn cote_a_cote_garde_les_deux_zones() {
        let a = solid(200, 100, [255, 255, 255]);
        let b = solid(200, 100, [0, 0, 0]);
        let s = side_by_side(&a, &b, 40, 20, 80, 50);
        assert!(s.width() > 100 && s.height() > 30);
    }
}
