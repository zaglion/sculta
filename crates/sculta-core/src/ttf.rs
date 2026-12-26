//! Zero-dependency pure-Rust TrueType (`.ttf`) outline parser & 3D text extruder (#386).
//!
//! Reads standard TrueType tables (`head`, `maxp`, `cmap` format 4/12, `loca` short/long,
//! `glyf` simple + compound glyphs, `hmtx`), flattens quadratic Bézier glyph contours into
//! 2D loops, separates outer shells from inner holes by signed area, and extrudes each glyph
//! into a watertight [`PolyMesh`] via `make_extrude_2d_with_holes`.

use crate::curves::{make_extrude_2d_with_holes, poly_area_2d, pt_in_poly_2d};
use crate::math::Vec3;
use crate::mesh::PolyMesh;
use std::collections::HashMap;

struct FontTables<'a> {
    data: &'a [u8],
    units_per_em: f64,
    index_to_loc_format: i16,
    num_glyphs: u16,
    num_hmetrics: u16,
    cmap: &'a [u8],
    loca: &'a [u8],
    glyf: &'a [u8],
    hmtx: &'a [u8],
}

fn u16_be(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}
fn i16_be(b: &[u8], off: usize) -> Option<i16> {
    u16_be(b, off).map(|v| v as i16)
}
fn u32_be(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

impl<'a> FontTables<'a> {
    fn parse(data: &'a [u8], face_index: usize) -> Result<Self, String> {
        if data.len() < 12 {
            return Err("font: file too short to be a TrueType (.ttf/.ttc) font".into());
        }
        let table_dir_off = if &data[0..4] == b"ttcf" {
            let num_fonts = u32_be(data, 8).ok_or("font: truncated TTC header")? as usize;
            if num_fonts == 0 {
                return Err("font: TTC collection contains no faces".into());
            }
            if face_index >= num_fonts {
                return Err(format!(
                    "font: TTC face index {face_index} out of range (collection has {num_fonts} face(s))"
                ));
            }
            u32_be(data, 12 + face_index * 4)
                .ok_or("font: truncated TTC offset table")? as usize
        } else {
            if face_index != 0 {
                return Err(format!(
                    "font: face index {face_index} requires a TrueType Collection (.ttc)"
                ));
            }
            0
        };
        let sfnt = data
            .get(table_dir_off..table_dir_off + 4)
            .ok_or("font: TTC face offset out of bounds")?;
        if sfnt == b"OTTO" {
            return Err(
                "font: OpenType CFF (.otf) outlines are not supported; provide a TrueType (.ttf/.ttc) font"
                    .into(),
            );
        }
        if sfnt != b"\x00\x01\x00\x00" && sfnt != b"true" {
            return Err("font: unrecognized header (expected TrueType .ttf/.ttc)".into());
        }
        let num_tables = u16_be(data, table_dir_off + 4).ok_or("font: truncated header")? as usize;
        let mut dir: HashMap<[u8; 4], &'a [u8]> = HashMap::new();
        for i in 0..num_tables {
            let rec = table_dir_off + 12 + i * 16;
            let tag: [u8; 4] = data
                .get(rec..rec + 4)
                .ok_or("font: truncated table directory")?
                .try_into()
                .map_err(|_| "font: bad table tag")?;
            let off = u32_be(data, rec + 8).ok_or("font: bad table offset")? as usize;
            let len = u32_be(data, rec + 12).ok_or("font: bad table length")? as usize;
            if let Some(slice) = data.get(off..off.saturating_add(len)) {
                dir.insert(tag, slice);
            }
        }
        let head = *dir.get(b"head").ok_or("font: missing 'head' table")?;
        let maxp = *dir.get(b"maxp").ok_or("font: missing 'maxp' table")?;
        let hhea = *dir.get(b"hhea").ok_or("font: missing 'hhea' table")?;
        let cmap = *dir.get(b"cmap").ok_or("font: missing 'cmap' table")?;
        let loca = *dir.get(b"loca").ok_or("font: missing 'loca' table")?;
        let glyf = *dir.get(b"glyf").ok_or("font: missing 'glyf' table (not TrueType outlines)")?;
        let hmtx = *dir.get(b"hmtx").ok_or("font: missing 'hmtx' table")?;

        let units_per_em = u16_be(head, 18).ok_or("font: truncated head")? as f64;
        if units_per_em < 16.0 {
            return Err("font: invalid unitsPerEm".into());
        }
        let index_to_loc_format = i16_be(head, 50).ok_or("font: truncated head")?;
        let num_glyphs = u16_be(maxp, 4).ok_or("font: truncated maxp")?;
        let num_hmetrics = u16_be(hhea, 34).ok_or("font: truncated hhea")?;

        Ok(Self {
            data,
            units_per_em,
            index_to_loc_format,
            num_glyphs,
            num_hmetrics,
            cmap,
            loca,
            glyf,
            hmtx,
        })
    }

    fn glyph_id(&self, ch: char) -> u16 {
        let cp = ch as u32;
        let Some(num_sub) = u16_be(self.cmap, 2) else {
            return 0;
        };
        let mut best_f4: Option<usize> = None;
        let mut best_f12: Option<usize> = None;
        for i in 0..(num_sub as usize) {
            let rec = 4 + i * 8;
            let Some(pid) = u16_be(self.cmap, rec) else { break };
            let Some(sub_off) = u32_be(self.cmap, rec + 4).map(|v| v as usize) else { break };
            let Some(fmt) = u16_be(self.cmap, sub_off) else { continue };
            if pid == 0 || pid == 3 {
                if fmt == 12 {
                    best_f12 = Some(sub_off);
                } else if fmt == 4 && best_f4.is_none() {
                    best_f4 = Some(sub_off);
                }
            }
        }
        if let Some(off) = best_f12 {
            if let Some(n_groups) = u32_be(self.cmap, off + 12) {
                for g in 0..(n_groups as usize).min(65_536) {
                    let go = off + 16 + g * 12;
                    let (Some(start), Some(end), Some(gid0)) = (
                        u32_be(self.cmap, go),
                        u32_be(self.cmap, go + 4),
                        u32_be(self.cmap, go + 8),
                    ) else {
                        break;
                    };
                    if cp >= start && cp <= end {
                        return (gid0 + (cp - start)) as u16;
                    }
                }
            }
        }
        if let Some(off) = best_f4 {
            if cp <= 0xFFFF {
                let seg_count = (u16_be(self.cmap, off + 6).unwrap_or(0) / 2) as usize;
                let end_off = off + 14;
                let start_off = end_off + seg_count * 2 + 2;
                let delta_off = start_off + seg_count * 2;
                let range_off = delta_off + seg_count * 2;
                for s in 0..seg_count {
                    let end = u16_be(self.cmap, end_off + s * 2).unwrap_or(0) as u32;
                    let start = u16_be(self.cmap, start_off + s * 2).unwrap_or(0) as u32;
                    if cp >= start && cp <= end {
                        let delta = i16_be(self.cmap, delta_off + s * 2).unwrap_or(0) as i32;
                        let ro_pos = range_off + s * 2;
                        let ro = u16_be(self.cmap, ro_pos).unwrap_or(0) as usize;
                        if ro == 0 {
                            return ((cp as i32 + delta) & 0xFFFF) as u16;
                        }
                        let idx_off = ro_pos + ro + ((cp - start) as usize) * 2;
                        let gid = u16_be(self.cmap, idx_off).unwrap_or(0);
                        return if gid == 0 {
                            0
                        } else {
                            ((gid as i32 + delta) & 0xFFFF) as u16
                        };
                    }
                }
            }
        }
        0
    }

    fn advance_width(&self, gid: u16) -> f64 {
        let idx = (gid as usize).min(self.num_hmetrics.saturating_sub(1) as usize);
        u16_be(self.hmtx, idx * 4).unwrap_or((self.units_per_em * 0.5) as u16) as f64
    }

    fn glyph_slice(&self, gid: u16) -> Option<&'a [u8]> {
        if gid >= self.num_glyphs {
            return None;
        }
        let g = gid as usize;
        let (start, end) = if self.index_to_loc_format == 0 {
            let a = (u16_be(self.loca, g * 2)? as usize) * 2;
            let b = (u16_be(self.loca, (g + 1) * 2)? as usize) * 2;
            (a, b)
        } else {
            let a = u32_be(self.loca, g * 4)? as usize;
            let b = u32_be(self.loca, (g + 1) * 4)? as usize;
            (a, b)
        };
        if end <= start {
            return None;
        }
        self.glyf.get(start..end)
    }

    fn extract_contours(&self, gid: u16, depth: usize) -> Vec<Vec<(f64, f64)>> {
        if depth > 6 {
            return Vec::new();
        }
        let Some(g) = self.glyph_slice(gid) else {
            return Vec::new();
        };
        let Some(n_contours) = i16_be(g, 0) else {
            return Vec::new();
        };
        if n_contours >= 0 {
            self.extract_simple_contours(g, n_contours as usize)
        } else {
            self.extract_compound_contours(g, depth + 1)
        }
    }

    fn extract_simple_contours(&self, g: &[u8], n_contours: usize) -> Vec<Vec<(f64, f64)>> {
        if n_contours == 0 {
            return Vec::new();
        }
        let mut ends = Vec::with_capacity(n_contours);
        for c in 0..n_contours {
            let Some(e) = u16_be(g, 10 + c * 2) else { return Vec::new() };
            ends.push(e as usize);
        }
        let n_pts = ends.last().copied().unwrap_or(0) + 1;
        let instr_off = 10 + n_contours * 2;
        let Some(instr_len) = u16_be(g, instr_off) else { return Vec::new() };
        let mut p = instr_off + 2 + instr_len as usize;

        let mut flags = Vec::with_capacity(n_pts);
        while flags.len() < n_pts {
            let Some(&fl) = g.get(p) else { return Vec::new() };
            p += 1;
            flags.push(fl);
            if fl & 0x08 != 0 {
                let Some(&rep) = g.get(p) else { return Vec::new() };
                p += 1;
                for _ in 0..rep {
                    if flags.len() < n_pts {
                        flags.push(fl);
                    }
                }
            }
        }

        let mut xs = vec![0i32; n_pts];
        let mut cur_x = 0i32;
        for (i, &fl) in flags.iter().enumerate() {
            let dx = if fl & 0x02 != 0 {
                let Some(&v) = g.get(p) else { return Vec::new() };
                p += 1;
                if fl & 0x10 != 0 { v as i32 } else { -(v as i32) }
            } else if fl & 0x10 != 0 {
                0
            } else {
                let Some(v) = i16_be(g, p) else { return Vec::new() };
                p += 2;
                v as i32
            };
            cur_x += dx;
            xs[i] = cur_x;
        }

        let mut ys = vec![0i32; n_pts];
        let mut cur_y = 0i32;
        for (i, &fl) in flags.iter().enumerate() {
            let dy = if fl & 0x04 != 0 {
                let Some(&v) = g.get(p) else { return Vec::new() };
                p += 1;
                if fl & 0x20 != 0 { v as i32 } else { -(v as i32) }
            } else if fl & 0x20 != 0 {
                0
            } else {
                let Some(v) = i16_be(g, p) else { return Vec::new() };
                p += 2;
                v as i32
            };
            cur_y += dy;
            ys[i] = cur_y;
        }

        let mut contours = Vec::with_capacity(n_contours);
        let mut start = 0usize;
        for end in ends {
            if end < start || end >= n_pts {
                break;
            }
            let raw: Vec<((f64, f64), bool)> = (start..=end)
                .map(|i| ((xs[i] as f64, ys[i] as f64), flags[i] & 0x01 != 0))
                .collect();
            let poly = flatten_ttf_contour(&raw, 4);
            if poly.len() >= 3 && poly_area_2d(&poly).abs() > 1e-6 {
                contours.push(poly);
            }
            start = end + 1;
        }
        contours
    }

    fn extract_compound_contours(&self, g: &[u8], depth: usize) -> Vec<Vec<(f64, f64)>> {
        let mut p = 10usize;
        let mut out = Vec::new();
        while let Some(fl) = u16_be(g, p) {
            let Some(sub_gid) = u16_be(g, p + 2) else { break };
            p += 4;
            let (dx, dy) = if fl & 0x0001 != 0 {
                let (Some(a), Some(b)) = (i16_be(g, p), i16_be(g, p + 2)) else { break };
                p += 4;
                if fl & 0x0002 != 0 { (a as f64, b as f64) } else { (0.0, 0.0) }
            } else {
                let (Some(&a), Some(&b)) = (g.get(p), g.get(p + 1)) else { break };
                p += 2;
                if fl & 0x0002 != 0 { ((a as i8) as f64, (b as i8) as f64) } else { (0.0, 0.0) }
            };
            let (mut m00, mut m01, mut m10, mut m11) = (1.0, 0.0, 0.0, 1.0);
            if fl & 0x0008 != 0 {
                let Some(s) = i16_be(g, p) else { break };
                p += 2;
                let sv = (s as f64) / 16384.0;
                m00 = sv;
                m11 = sv;
            } else if fl & 0x0040 != 0 {
                let (Some(sx), Some(sy)) = (i16_be(g, p), i16_be(g, p + 2)) else { break };
                p += 4;
                m00 = (sx as f64) / 16384.0;
                m11 = (sy as f64) / 16384.0;
            } else if fl & 0x0080 != 0 {
                let (Some(a), Some(b), Some(c), Some(d)) =
                    (i16_be(g, p), i16_be(g, p + 2), i16_be(g, p + 4), i16_be(g, p + 6))
                else {
                    break;
                };
                p += 8;
                m00 = (a as f64) / 16384.0;
                m01 = (b as f64) / 16384.0;
                m10 = (c as f64) / 16384.0;
                m11 = (d as f64) / 16384.0;
            }
            for mut c in self.extract_contours(sub_gid, depth) {
                for pt in &mut c {
                    let (x, y) = *pt;
                    *pt = (m00 * x + m10 * y + dx, m01 * x + m11 * y + dy);
                }
                out.push(c);
            }
            if fl & 0x0020 == 0 {
                break;
            }
        }
        let _ = self.data.len();
        out
    }
}

fn flatten_ttf_contour(pts: &[((f64, f64), bool)], steps: usize) -> Vec<(f64, f64)> {
    let n = pts.len();
    if n < 2 {
        return Vec::new();
    }
    let mid = |a: (f64, f64), b: (f64, f64)| -> (f64, f64) { (0.5 * (a.0 + b.0), 0.5 * (a.1 + b.1)) };
    // Build expanded quadratic segments starting from an on-curve point.
    let first_on = pts.iter().position(|p| p.1);
    let mut seq: Vec<((f64, f64), bool)> = Vec::with_capacity(n + 2);
    if let Some(idx) = first_on {
        for k in 0..n {
            seq.push(pts[(idx + k) % n]);
        }
        seq.push(pts[idx]);
    } else {
        let start = mid(pts[n - 1].0, pts[0].0);
        seq.push((start, true));
        for &pt in pts {
            seq.push(pt);
        }
        seq.push((start, true));
    }

    let mut out: Vec<(f64, f64)> = Vec::new();
    let mut push_unique = |pt: (f64, f64)| {
        if out.last().is_none_or(|q| (q.0 - pt.0).hypot(q.1 - pt.1) > 1e-4) {
            out.push(pt);
        }
    };

    let mut i = 0usize;
    while i + 1 < seq.len() {
        let (p0, _) = seq[i];
        let (p1, on1) = seq[i + 1];
        if on1 {
            push_unique(p0);
            i += 1;
        } else {
            let ctrl = p1;
            let (p2, next_i) = if i + 2 < seq.len() && seq[i + 2].1 {
                (seq[i + 2].0, i + 2)
            } else if i + 2 < seq.len() {
                (mid(ctrl, seq[i + 2].0), i + 1)
            } else {
                (seq[0].0, i + 1)
            };
            for s in 0..steps {
                let t = (s as f64) / (steps as f64);
                let omt = 1.0 - t;
                let x = omt * omt * p0.0 + 2.0 * omt * t * ctrl.0 + t * t * p2.0;
                let y = omt * omt * p0.1 + 2.0 * omt * t * ctrl.1 + t * t * p2.1;
                push_unique((x, y));
            }
            if next_i == i + 1 {
                seq[i + 1] = (p2, true);
            }
            i = next_i;
        }
    }
    if out.len() >= 2 && (out[0].0 - out[out.len() - 1].0).hypot(out[0].1 - out[out.len() - 1].1) < 1e-4 {
        out.pop();
    }
    out
}

/// Find the first face index in a TrueType/Collection byte buffer whose `name` table matches
/// `face_name` (case-insensitive match against subfamily, full name, PostScript name, or family).
pub fn find_ttf_face_by_name(data: &[u8], face_name: &str) -> Result<usize, String> {
    let target = face_name.trim().to_ascii_lowercase();
    if target.is_empty() {
        return Err("font: face_name must not be empty".into());
    }
    let dirs: Vec<usize> = if data.len() >= 12 && &data[0..4] == b"ttcf" {
        let num_fonts = u32_be(data, 8).ok_or("font: truncated TTC header")? as usize;
        let mut out = Vec::with_capacity(num_fonts);
        for i in 0..num_fonts {
            out.push(
                u32_be(data, 12 + i * 4)
                    .ok_or("font: truncated TTC offset table")? as usize,
            );
        }
        out
    } else if data.len() >= 12 {
        vec![0]
    } else {
        return Err("font: file too short to be a TrueType (.ttf/.ttc) font".into());
    };

    let mut available: Vec<String> = Vec::new();
    let mut family_match: Option<usize> = None;

    for (idx, &dir_off) in dirs.iter().enumerate() {
        let Some(num_tables) = u16_be(data, dir_off + 4) else {
            continue;
        };
        let mut name_table: Option<&[u8]> = None;
        for i in 0..(num_tables as usize) {
            let rec = dir_off + 12 + i * 16;
            let Some(tag) = data.get(rec..rec + 4) else {
                break;
            };
            if tag == b"name" {
                let (Some(off), Some(len)) = (u32_be(data, rec + 8), u32_be(data, rec + 12))
                else {
                    break;
                };
                name_table = data.get(off as usize..(off as usize).saturating_add(len as usize));
                break;
            }
        }
        let Some(nt) = name_table else {
            continue;
        };
        let (Some(count), Some(str_off)) = (u16_be(nt, 2), u16_be(nt, 4)) else {
            continue;
        };
        let str_base = str_off as usize;
        let mut sub_label = None;
        let mut full_label = None;
        for i in 0..(count as usize) {
            let rec = 6 + i * 12;
            let (Some(pid), Some(name_id), Some(len), Some(off)) = (
                u16_be(nt, rec),
                u16_be(nt, rec + 6),
                u16_be(nt, rec + 8),
                u16_be(nt, rec + 10),
            ) else {
                break;
            };
            if !matches!(name_id, 1 | 2 | 4 | 6) {
                continue;
            }
            let s0 = str_base.saturating_add(off as usize);
            let Some(raw) = nt.get(s0..s0.saturating_add(len as usize)) else {
                continue;
            };
            let decoded = if pid == 0 || pid == 3 {
                let units: Vec<u16> = raw
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16_lossy(&units)
            } else if pid == 1 {
                raw.iter().map(|&b| b as char).collect()
            } else {
                continue;
            };
            let trimmed = decoded.trim();
            if trimmed.is_empty() {
                continue;
            }
            if name_id == 2 && sub_label.is_none() {
                sub_label = Some(trimmed.to_string());
            } else if name_id == 4 && full_label.is_none() {
                full_label = Some(trimmed.to_string());
            }
            if trimmed.to_ascii_lowercase() == target {
                if matches!(name_id, 2 | 4 | 6) {
                    return Ok(idx);
                }
                if family_match.is_none() {
                    family_match = Some(idx);
                }
            }
        }
        if let Some(label) = full_label.or(sub_label) {
            available.push(format!("{idx}: {label}"));
        }
    }
    if let Some(idx) = family_match {
        return Ok(idx);
    }
    let avail = if available.is_empty() {
        "(none found in 'name' table)".to_string()
    } else {
        available.join(", ")
    };
    Err(format!("font: no face named '{face_name}' found (available: {avail})"))
}

/// Extrude UTF-8 `text` using a TrueType (`.ttf` / `.ttc`) font byte buffer into a watertight [`PolyMesh`] (#386).
pub fn make_text_3d_ttf(
    text: &str,
    font_bytes: &[u8],
    height: f64,
    depth: f64,
    op_id: u32,
) -> Result<PolyMesh, String> {
    make_text_3d_ttf_face_tracked(text, font_bytes, height, depth, 0, 0.0, op_id)
}

/// Like [`make_text_3d_ttf`], adding `tracking` (in model units) between successive glyph advances.
pub fn make_text_3d_ttf_tracked(
    text: &str,
    font_bytes: &[u8],
    height: f64,
    depth: f64,
    tracking: f64,
    op_id: u32,
) -> Result<PolyMesh, String> {
    make_text_3d_ttf_face_tracked(text, font_bytes, height, depth, 0, tracking, op_id)
}

/// Like [`make_text_3d_ttf`], selecting `face_index` from a TrueType Collection (`.ttc`).
pub fn make_text_3d_ttf_face(
    text: &str,
    font_bytes: &[u8],
    height: f64,
    depth: f64,
    face_index: usize,
    op_id: u32,
) -> Result<PolyMesh, String> {
    make_text_3d_ttf_face_tracked(text, font_bytes, height, depth, face_index, 0.0, op_id)
}

/// Like [`make_text_3d_ttf`], selecting `face_index` from a TrueType Collection (`.ttc`) and adding `tracking`.
pub fn make_text_3d_ttf_face_tracked(
    text: &str,
    font_bytes: &[u8],
    height: f64,
    depth: f64,
    face_index: usize,
    tracking: f64,
    op_id: u32,
) -> Result<PolyMesh, String> {
    if !height.is_finite() || height <= 1e-6 {
        return Err(format!("text3d: height must be finite and > 0 (got {height})"));
    }
    if !depth.is_finite() || depth <= 1e-6 {
        return Err(format!("text3d: depth must be finite and > 0 (got {depth})"));
    }
    if !tracking.is_finite() {
        return Err(format!("text3d: tracking must be finite (got {tracking})"));
    }
    let font = FontTables::parse(font_bytes, face_index)?;
    let scale = height / font.units_per_em;
    let hz = depth * 0.5;

    let mut combined = PolyMesh::new();
    let mut pen_x = 0.0f64;
    let mut rendered_any = false;

    for ch in text.chars() {
        let gid = font.glyph_id(ch);
        let adv = font.advance_width(gid) * scale;
        let raw_contours = font.extract_contours(gid, 0);
        if !raw_contours.is_empty() {
            // Scale and translate each contour by pen_x.
            let contours: Vec<Vec<(f64, f64)>> = raw_contours
                .into_iter()
                .map(|c| {
                    c.into_iter()
                        .map(|(x, y)| (pen_x + x * scale, y * scale))
                        .collect()
                })
                .collect();

            // Classify contours by nesting depth (even = outer CCW, odd = hole CW).
            let mut outers: Vec<(usize, Vec<(f64, f64)>)> = Vec::new();
            let mut holes: Vec<(usize, Vec<(f64, f64)>)> = Vec::new();
            for (ci, c) in contours.iter().enumerate() {
                let probe = c[0];
                let mut depth_inside = 0usize;
                for (oj, other) in contours.iter().enumerate() {
                    if oj != ci && pt_in_poly_2d(probe, other) {
                        depth_inside += 1;
                    }
                }
                let mut norm = c.clone();
                if depth_inside % 2 == 0 {
                    if poly_area_2d(&norm) < 0.0 {
                        norm.reverse();
                    }
                    outers.push((ci, norm));
                } else {
                    if poly_area_2d(&norm) > 0.0 {
                        norm.reverse();
                    }
                    holes.push((ci, norm));
                }
            }

            for (_, outer) in outers {
                let my_holes: Vec<Vec<(f64, f64)>> = holes
                    .iter()
                    .filter(|(_, h)| pt_in_poly_2d(h[0], &outer))
                    .map(|(_, h)| h.clone())
                    .collect();
                let glyph_mesh = make_extrude_2d_with_holes(&outer, &my_holes, -hz, hz, op_id)?;
                combined.append_mesh(&glyph_mesh);
                rendered_any = true;
            }
        }
        pen_x += adv + tracking;
    }

    if !rendered_any {
        return Err(format!("text3d: font produced no outline geometry for '{text}'"));
    }
    // Center horizontally in X around origin (matching built-in make_text_3d convention).
    let bb = combined.aabb();
    if bb.is_valid() {
        let cx = 0.5 * (bb.min.x + bb.max.x);
        let cy = 0.5 * (bb.min.y + bb.max.y);
        combined.translate(Vec3::new(-cx, -cy, 0.0));
    }
    combined.tag_all_faces("text");
    Ok(combined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invariants::{lint_part_invariants, LintOptions, MeshInvariants};

    /// Build a minimal valid TrueType font in memory with square glyphs mapped to 'A' and 'B'.
    fn minimal_two_glyph_ttf() -> Vec<u8> {
        let mut head = vec![0u8; 54];
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        head[50..52].copy_from_slice(&1i16.to_be_bytes());

        let mut maxp = vec![0u8; 6];
        maxp[4..6].copy_from_slice(&3u16.to_be_bytes());

        let mut hhea = vec![0u8; 36];
        hhea[34..36].copy_from_slice(&3u16.to_be_bytes());

        let mut hmtx = Vec::new();
        for _ in 0..3 {
            hmtx.extend_from_slice(&600u16.to_be_bytes());
            hmtx.extend_from_slice(&0i16.to_be_bytes());
        }

        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&10u16.to_be_bytes());
        cmap.extend_from_slice(&12u32.to_be_bytes());
        cmap.extend_from_slice(&12u16.to_be_bytes());
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&28u32.to_be_bytes());
        cmap.extend_from_slice(&0u32.to_be_bytes());
        cmap.extend_from_slice(&1u32.to_be_bytes());
        cmap.extend_from_slice(&(b'A' as u32).to_be_bytes());
        cmap.extend_from_slice(&(b'B' as u32).to_be_bytes());
        cmap.extend_from_slice(&1u32.to_be_bytes());

        let mut square = Vec::new();
        square.extend_from_slice(&1i16.to_be_bytes());
        square.extend_from_slice(&0i16.to_be_bytes());
        square.extend_from_slice(&0i16.to_be_bytes());
        square.extend_from_slice(&400i16.to_be_bytes());
        square.extend_from_slice(&500i16.to_be_bytes());
        square.extend_from_slice(&3u16.to_be_bytes());
        square.extend_from_slice(&0u16.to_be_bytes());
        square.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
        for dx in [0i16, 400, 0, -400] {
            square.extend_from_slice(&dx.to_be_bytes());
        }
        for dy in [0i16, 0, 500, 0] {
            square.extend_from_slice(&dy.to_be_bytes());
        }
        let mut glyf = Vec::with_capacity(square.len() * 2);
        glyf.extend_from_slice(&square);
        glyf.extend_from_slice(&square);

        let mut loca = Vec::new();
        loca.extend_from_slice(&0u32.to_be_bytes());
        loca.extend_from_slice(&0u32.to_be_bytes());
        loca.extend_from_slice(&(square.len() as u32).to_be_bytes());
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());

        let tables: [([u8; 4], Vec<u8>); 7] = [
            (*b"cmap", cmap),
            (*b"glyf", glyf),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"hmtx", hmtx),
            (*b"loca", loca),
            (*b"maxp", maxp),
        ];

        let mut out = Vec::new();
        out.extend_from_slice(b"\x00\x01\x00\x00");
        out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        let mut data_off = 12 + tables.len() * 16;
        for (tag, bytes) in &tables {
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(data_off as u32).to_be_bytes());
            out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            data_off += bytes.len();
        }
        for (_, bytes) in &tables {
            out.extend_from_slice(bytes);
        }
        out
    }

    fn single_glyph_tables(width: i16) -> Vec<([u8; 4], Vec<u8>)> {
        let mut head = vec![0u8; 54];
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        head[50..52].copy_from_slice(&1i16.to_be_bytes());

        let mut maxp = vec![0u8; 6];
        maxp[4..6].copy_from_slice(&2u16.to_be_bytes());

        let mut hhea = vec![0u8; 36];
        hhea[34..36].copy_from_slice(&2u16.to_be_bytes());

        let mut hmtx = Vec::new();
        for _ in 0..2 {
            hmtx.extend_from_slice(&600u16.to_be_bytes());
            hmtx.extend_from_slice(&0i16.to_be_bytes());
        }

        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&10u16.to_be_bytes());
        cmap.extend_from_slice(&12u32.to_be_bytes());
        cmap.extend_from_slice(&12u16.to_be_bytes());
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&28u32.to_be_bytes());
        cmap.extend_from_slice(&0u32.to_be_bytes());
        cmap.extend_from_slice(&1u32.to_be_bytes());
        cmap.extend_from_slice(&(b'A' as u32).to_be_bytes());
        cmap.extend_from_slice(&(b'A' as u32).to_be_bytes());
        cmap.extend_from_slice(&1u32.to_be_bytes());

        let mut glyf = Vec::new();
        glyf.extend_from_slice(&1i16.to_be_bytes());
        glyf.extend_from_slice(&0i16.to_be_bytes());
        glyf.extend_from_slice(&0i16.to_be_bytes());
        glyf.extend_from_slice(&width.to_be_bytes());
        glyf.extend_from_slice(&500i16.to_be_bytes());
        glyf.extend_from_slice(&3u16.to_be_bytes());
        glyf.extend_from_slice(&0u16.to_be_bytes());
        glyf.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
        for dx in [0i16, width, 0, -width] {
            glyf.extend_from_slice(&dx.to_be_bytes());
        }
        for dy in [0i16, 0, 500, 0] {
            glyf.extend_from_slice(&dy.to_be_bytes());
        }

        let mut loca = Vec::new();
        loca.extend_from_slice(&0u32.to_be_bytes());
        loca.extend_from_slice(&0u32.to_be_bytes());
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());

        vec![
            (*b"cmap", cmap),
            (*b"glyf", glyf),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"hmtx", hmtx),
            (*b"loca", loca),
            (*b"maxp", maxp),
        ]
    }

    fn minimal_two_face_ttc() -> Vec<u8> {
        let f0 = single_glyph_tables(300);
        let f1 = single_glyph_tables(700);
        let dir0_off = 20usize;
        let dir_size = 12 + 7 * 16;
        let dir1_off = dir0_off + dir_size;
        let mut data_off = dir1_off + dir_size;

        let mut out = Vec::new();
        out.extend_from_slice(b"ttcf");
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&2u32.to_be_bytes());
        out.extend_from_slice(&(dir0_off as u32).to_be_bytes());
        out.extend_from_slice(&(dir1_off as u32).to_be_bytes());

        let mut table_data = Vec::new();
        for tables in [&f0, &f1] {
            out.extend_from_slice(b"\x00\x01\x00\x00");
            out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
            out.extend_from_slice(&[0u8; 6]);
            for (tag, bytes) in tables {
                out.extend_from_slice(tag);
                out.extend_from_slice(&0u32.to_be_bytes());
                out.extend_from_slice(&(data_off as u32).to_be_bytes());
                out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                table_data.extend_from_slice(bytes);
                data_off += bytes.len();
            }
        }
        out.extend_from_slice(&table_data);
        out
    }

    #[test]
    fn multi_glyph_ttf_tags_all_faces_as_text_without_floating_shell() {
        let font = minimal_two_glyph_ttf();
        let mesh = match make_text_3d_ttf("AB", &font, 10.0, 2.0, 1) {
            Ok(m) => m,
            Err(e) => panic!("synthetic TTF should extrude cleanly: {e}"),
        };
        let inv = MeshInvariants::compute(&mesh);
        assert!(inv.watertight, "TTF text mesh must be watertight");
        assert!(inv.components >= 2, "two glyphs should form multiple shells");
        assert_eq!(
            inv.tags.get("text").copied(),
            Some(inv.faces),
            "every face of TTF text3d must carry the \"text\" tag"
        );
        let mut findings = Vec::new();
        lint_part_invariants("TTF_Label", &inv, 1, LintOptions::default(), &mut findings);
        assert!(
            !findings.iter().any(|f| f.code == "FLOATING_SHELL"),
            "multi-glyph TTF text must not emit FLOATING_SHELL: {findings:?}"
        );
    }

    #[test]
    fn ttf_tracking_widens_advance_between_glyphs() {
        let font = minimal_two_glyph_ttf();
        let tight = make_text_3d_ttf_tracked("AB", &font, 10.0, 2.0, 0.0, 1).expect("tight");
        let wide = make_text_3d_ttf_tracked("AB", &font, 10.0, 2.0, 3.5, 1).expect("wide");
        let w_tight = tight.aabb().max.x - tight.aabb().min.x;
        let w_wide = wide.aabb().max.x - wide.aabb().min.x;
        assert!(
            ((w_wide - w_tight) - 3.5).abs() < 1e-6,
            "expected width delta 3.5, got {w_wide} - {w_tight} = {}",
            w_wide - w_tight
        );
    }

    #[test]
    fn ttc_selects_requested_face_and_rejects_out_of_range() {
        let ttc = minimal_two_face_ttc();
        let m0 = make_text_3d_ttf_face("A", &ttc, 10.0, 2.0, 0, 1).expect("face 0");
        let m1 = make_text_3d_ttf_face("A", &ttc, 10.0, 2.0, 1, 1).expect("face 1");
        let w0 = m0.aabb().max.x - m0.aabb().min.x;
        let w1 = m1.aabb().max.x - m1.aabb().min.x;
        assert!((w0 - 3.0).abs() < 1e-6, "face 0 width expected 3.0, got {w0}");
        assert!((w1 - 7.0).abs() < 1e-6, "face 1 width expected 7.0, got {w1}");
        let err = make_text_3d_ttf_face("A", &ttc, 10.0, 2.0, 2, 1)
            .expect_err("face 2 must fail");
        assert!(err.contains("out of range"), "unexpected error: {err}");
    }

    #[test]
    fn ttc_finds_face_by_name_table() {
        fn build_name_table(subfamily: &str, full: &str) -> Vec<u8> {
            let enc = |s: &str| -> Vec<u8> {
                s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect()
            };
            let s2 = enc(subfamily);
            let s4 = enc(full);
            let mut nt = Vec::new();
            nt.extend_from_slice(&0u16.to_be_bytes()); // format
            nt.extend_from_slice(&2u16.to_be_bytes()); // count
            nt.extend_from_slice(&(6u16 + 24).to_be_bytes()); // stringOffset
            // record 0: subfamily (nameID 2)
            nt.extend_from_slice(&3u16.to_be_bytes()); // platformID=3
            nt.extend_from_slice(&1u16.to_be_bytes()); // encodingID=1
            nt.extend_from_slice(&0x0409u16.to_be_bytes()); // lang=en-US
            nt.extend_from_slice(&2u16.to_be_bytes()); // nameID=2
            nt.extend_from_slice(&(s2.len() as u16).to_be_bytes());
            nt.extend_from_slice(&0u16.to_be_bytes());
            // record 1: full name (nameID 4)
            nt.extend_from_slice(&3u16.to_be_bytes());
            nt.extend_from_slice(&1u16.to_be_bytes());
            nt.extend_from_slice(&0x0409u16.to_be_bytes());
            nt.extend_from_slice(&4u16.to_be_bytes());
            nt.extend_from_slice(&(s4.len() as u16).to_be_bytes());
            nt.extend_from_slice(&(s2.len() as u16).to_be_bytes());
            nt.extend_from_slice(&s2);
            nt.extend_from_slice(&s4);
            nt
        }

        let mut f0 = single_glyph_tables(300);
        f0.push((*b"name", build_name_table("Regular", "Demo Regular")));
        let mut f1 = single_glyph_tables(700);
        f1.push((*b"name", build_name_table("Bold", "Demo Bold")));

        let dir0_off = 20usize;
        let dir_size = 12 + 8 * 16;
        let dir1_off = dir0_off + dir_size;
        let mut data_off = dir1_off + dir_size;
        let mut ttc = Vec::new();
        ttc.extend_from_slice(b"ttcf");
        ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc.extend_from_slice(&2u32.to_be_bytes());
        ttc.extend_from_slice(&(dir0_off as u32).to_be_bytes());
        ttc.extend_from_slice(&(dir1_off as u32).to_be_bytes());
        let mut table_data = Vec::new();
        for tables in [&f0, &f1] {
            ttc.extend_from_slice(b"\x00\x01\x00\x00");
            ttc.extend_from_slice(&(tables.len() as u16).to_be_bytes());
            ttc.extend_from_slice(&[0u8; 6]);
            for (tag, bytes) in tables {
                ttc.extend_from_slice(tag);
                ttc.extend_from_slice(&0u32.to_be_bytes());
                ttc.extend_from_slice(&(data_off as u32).to_be_bytes());
                ttc.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                table_data.extend_from_slice(bytes);
                data_off += bytes.len();
            }
        }
        ttc.extend_from_slice(&table_data);

        assert_eq!(find_ttf_face_by_name(&ttc, "regular").unwrap(), 0);
        assert_eq!(find_ttf_face_by_name(&ttc, "Bold").unwrap(), 1);
        assert_eq!(find_ttf_face_by_name(&ttc, "Demo Bold").unwrap(), 1);
        let err = find_ttf_face_by_name(&ttc, "Italic").unwrap_err();
        assert!(err.contains("Demo Bold"), "error should list available faces: {err}");
    }
}
