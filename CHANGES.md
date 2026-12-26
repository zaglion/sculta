# Fork Changes (vs upstream `v0.5.1` @ `6b63c23`)

> Personal fork of [`wrong-nebula/sculta`](https://github.com/wrong-nebula/sculta) (not affiliated).
> `main` stays an unmodified mirror of `upstream/main`; all changes live on isolated topic branches
> and are combined on `fork/integration`. See [`NOTICE`](NOTICE) for GPLv3 §5a modification notices.

## Summary

| Patch | Branch | Scope | Change |
|---|---|---|---|
| **P0** | `fork/p0-ttf-text-tag` (`c8df005`) | `sculta-core` | Tag TTF/TTC `text3d` faces as `"text"` (matches built-in font) so multi-glyph labels stop triggering false `FLOATING_SHELL` warnings. |
| **P1** | `fork/p1-grazing-gap-display` (`1dbb524`) | `sculta-core` | Demote `GRAZING_GAP` from `WARN` to `INFO` (`intended: display`) when either part carries `intent("display")`. |
| **P2** | `fork/p2-text3d-tracking` (`e6ea0ac`) | `sculta-core`, `sculta-lang` | Add `tracking=` kwarg (model units between glyph advances) to `text3d`/`text` for both TrueType and built-in fonts. |
| **P3** | `fork/p3-ttc-fonts` (`a91c2e9`) | `sculta-core`, `sculta-lang` | Support TrueType Collection (`.ttc` / `ttcf`) headers and `face=` index selection (default `0`) in `text3d`/`text`. |
| **P3b** | `fork/p3b-ttc-face-name` (`7f7dbda`) | `sculta-core`, `sculta-lang` | Add `face_name=` lookup via the `.ttc` `name` table (lists available faces on mismatch). |
| **P4** | `fork/p4-camera-aa` (`bdd524f`) | `sculta-core`, `sculta-cli` | Allow `--aa` with `--camera` (2× supersampled frame + 2×2 box downsample). |
| **P5** | `fork/p5-camera-bg` (`108fbfe`) | `sculta-core`, `sculta-cli` | Add `--bg #RRGGBB` / `R,G,B` solid background color and `--transparent` RGBA PNG support for named previews and `--camera`. |
| **P5b** | `fork/p5b-bg-gradient` (`142fe45`) | `sculta-core`, `sculta-cli` | Extend `--bg` to accept a 2-stop vertical gradient (`#TOP,#BOTTOM` or `R,G,B;R,G,B`). |
| **P6** | `fork/p6-studio-rig` (`4f063e5`) | `sculta-core`, `sculta-cli` | Add `--studio rig.json` (`StudioRigConfig`) to override 3-point light directions/intensities and softbox `env_strength`. |
| **P7** | `fork/p7-blend-post-hook` (`55a927d`) | `sculta-core` | Add `SCULTA_BLEND_POST=<script.py>` hook in the `.blend` bridge (runs via `runpy.run_path` between `import_scene.gltf` and `save_as_mainfile`). |

All existing `sculta-core` public function signatures (`make_text_3d`, `make_text_3d_ttf`,
`render_camera_bytes`, `render_camera_png_bytes`) remain backwards-compatible.

---

## Visual & CLI Examples (Generic)

### P4 — `--aa` with `--camera` (2× supersampling)

Left: `sculta render --scene --camera cam.json` (1×, aliased diagonal edges).
Right: `sculta render --scene --camera cam.json --aa` (2× supersampled, 200×150 crop scaled 2× nearest-neighbor).

![Camera AA before and after](docs/fork-changes/p4_camera_aa.png)

### P2 — `tracking=` kwarg on `text3d`

Top: `text3d("SCULTA", height=6, depth=1.2, tracking=0)` — width **`29.97` mm** (`vol=68.454`).
Bottom: `text3d("SCULTA", height=6, depth=1.2, tracking=1.6)` — width **`37.97` mm** (`vol=68.454`, `+8.00` mm across 5 character gaps).

![text3d tracking before and after](docs/fork-changes/p2_tracking.png)

### P0 — TTF/TTC `text3d` face tagging (`FLOATING_SHELL` fix)

```text
# Before (6b63c23): multi-glyph TTF text lacks the "text" tag
tags: bottom(97) hole(3) side(100) top(97)
lint[WARN|FLOATING_SHELL]: 4 disconnected shells in one part

# After (fork/p0-ttf-text-tag): matches built-in make_text_3d
tags: bottom(97) hole(3) side(100) text(297) top(97)
# (no FLOATING_SHELL warning)
```

### P1 — `GRAZING_GAP` honors `intent("display")`

```text
# Before (6b63c23):
lint[WARN|GRAZING_GAP]: base<->decal: unintended micro-gap (min_dist=0.01000)

# After (fork/p1-grazing-gap-display):
lint[INFO|GRAZING_GAP]: base<->decal: micro-gap (min_dist=0.01000; intended: display)
```

### P3 — `.ttc` collection support and `face=` index

```sculta
text3d("HELLO", height=6, depth=0.5, font="Collection.ttc", face=0)
text3d("HELLO", height=6, depth=0.5, font="Collection.ttc", face=1)
```

`FontTables::parse` handles `ttcf` headers with absolute table offsets and rejects out-of-range
indices with an explicit error.

---

## Verification

- `cargo test -p sculta-core --lib -- ttf::tests grazing_gap camera`: all synthetic unit tests pass
  (no proprietary/system fonts committed).
- `cargo build --release`: clean build, zero warnings.
- Public APIs backwards-compatible; `--strict` watertightness rollback unchanged.

## Recommended GitHub layout

- Keep `main` as a clean fast-forward mirror of `wrong-nebula/sculta`.
- Set `fork/integration` (or a versioned branch) as the default branch on the fork if you want
  visitors to see `CHANGES.md` and this banner immediately without modifying `main`.
