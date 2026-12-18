# Desktop wallpaper underlay

A Phoenix Desktop setting that places a user-selected local image behind Discord's UI,
with cover sizing, a dim layer for readability, and a clear/restore path. This is the
implementation described in `desktop-wallpaper.md`: a static image (no animation or video),
Windows as the first supported target, built as native code rather than a theme token or a
plugin-only CSS rule.

## Layout

The feature lives in `crates/wallpaper` and is built in the three layers from the spec.

| Layer | Module | Responsibility |
|---|---|---|
| Image selection and persistence | `config`, `validate`, `storage` | Validate the picked file by name and content, copy its bytes into Phoenix-owned storage under a versioned relative name, and persist only that name plus a dimming value. No external path or image bytes are logged. |
| Root renderer underlay | `render`, `underlay` | `cover_crop` fits the image to each window and recrops on resize; the underlay paints below Discord's content and never intercepts input. `SoftwareUnderlay` is the reference path; `underlay_windows` is the native Windows layer. |
| Theme/readability integration | `theme` | Compose a dim translucent layer with Discord's semantic surfaces so text stays readable, and restore the prior theme state when disabled; never rewrite the user's theme files. |

`controller::WallpaperController` wires the three layers into the settings-facing API the
runtime calls: `select`, `set_dimming`, `clear`, `resize`, `config_json`, `load_config`.

## Acceptance test coverage

Unit tests (run on Linux, in CI here):

- `config` covers migration (v0 legacy path and v1 round-trip), clear/restore, path
  normalization (strips `/` and `\`, rejects `..`, control bytes, and whitespace), and the
  unsupported-version refusal.
- `validate` covers extension resolution, content sniffing (a renamed file is rejected),
  PNG/JPEG/WebP dimension probing, byte-size limits, and dimension limits.
- `storage` covers copy/load/remove round-trips for both `FsAssetStorage` and
  `MemoryAssetStorage`, path-traversal rejection, and persistence-failure behavior (the
  previous asset is left intact).
- `render` covers cover-cropping in landscape, portrait, and resized windows, full coverage
  with no transparent gaps, and center-to-center mapping.
- `theme` covers dim-layer scaling, `over` compositing, surface dimming, and snapshot
  save/restore.

Renderer and live-client tests (`tests/live_simulation.rs`) drive the same orchestration a
real client would: picker selection, persistence across a simulated restart, resize/redraw,
and clearing, against the software underlay and in-memory storage. This is the portable
counterpart to the Windows live test, which needs the pinned Windows client and the MSVC
runner.

Windows live-client verification (picker selection, persistence after restart, resize/redraw,
clearing) is performed on the `windows-latest` MSVC runner, as the spec requires. It is not
claimed from a Linux-only host.

## Windows integration point

`crates/wallpaper/src/underlay_windows.rs` is compiled only on Windows (the crate exposes it
via `#[cfg(windows)]` and `platform_underlay` selects it there). It holds the decoded RGBA
and dimming, recrops on `resize`, and releases the image resource on `clear` and on `Drop`.

The single spot that touches Discord's root view is `WindowsWallpaperUnderlay::repaint`,
marked with an `INTEGRATION:` note: invoke the runtime's GPUI root-layer paint with the
cover-scaled image composited under the content, then the dim layer at the configured
strength, and ensure the layer does not capture pointer or keyboard input. Filling in that
call (and the matching decode via the Windows Imaging Component) is the Windows-build work
that must be validated on the MSVC runner.

## Wiring into the runtime

To expose the setting in User Settings, the desktop runtime constructs a
`WallpaperController` with an `FsAssetStorage` rooted at a Phoenix-owned data directory and
the platform underlay from `platform_underlay()`, then:

- calls `select(name, raw_bytes, decoded)` from the native file picker (decoding the picked
  bytes to RGBA with the platform decoder),
- calls `set_dimming` from a settings slider,
- persists `controller.config_json()` and reloads it on startup via `load_config`, then
  re-selects the stored asset (decoding from storage),
- calls `clear` from the clear button, and `resize` on window resize.

The crate is dependency-light (only `serde`, `serde_json`, `log`) so it builds and tests on
the Linux host; only the native underlay is Windows-gated.
