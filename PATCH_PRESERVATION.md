# Patch preservation notes

This file records local-workspace patches that must be carried forward when synchronizing or replacing upstream files. Do not perform a wholesale file replacement without reapplying and checking these items.

## Local CAD fonts

- Browser font catalog: `web/fonts/fonts.json`
- Browser font assets: `web/fonts/`
- Local Windows workspace directory supplied by the maintainer: `C:\Users\sohue\IDEProjects\demo4\cadviewer\web\fonts`
- `web/index.html` must load the catalog from `./fonts/fonts.json` and font bytes from `./fonts/`; do not change these back to remote `raw.githubusercontent.com` URLs.
- Automatic font matching must always request `simplex.shx` and `gbcbig.shx`, even when a drawing does not explicitly name them.
- The local font directory is maintained in the user's workspace. Its full contents are not currently tracked in this repository, so do not assume a fresh clone contains the font binaries/catalog.

## Rust patches to preserve

These fixes are already committed on `main`; keep them when syncing upstream or replacing files:

- GPU renderer helper implementations in `src/render/gpu.rs`: commit `1abe101a70c813c0e2fd64d2bc792c6a1f385ca0`.
- WASM layer state APIs use `Vec<u8>`, and mutable layer borrows end before renderer recompilation: commit `4eeb18bfdc71d05a06b7378e83f0fa3653e98f9f`.
- Frontend converts WASM layer flag arrays to actual booleans: commit `143d8dd7ad65c9010a694e7176f73431f5ed5bd7`.
- `kind_of` is public because `render::mod` re-exports it: commit `c9ce766d5a208955ace16bf55b651deee981261c`.
- `web/src/lib.rs` includes `js_error` and imports `ObjectType`: commit `cd1f56743966aeedfbd628490cb87b811ea79622`.
- Hatch values created by explode are boxed: commit `860f1ad610fedd1f45d6911c6ca7b965a491fcc2`.
- Big Font encoding binds temporary character strings and SHX point scaling uses explicit vector multiplication: commit `e30ffe15705d680cfe040f0b471fe282a0b4e6bc`.
- Text encoding in `compile.rs` binds temporary character strings before encoding: commit `0b9cf41b7e68ccc32ba29b43858c966d413a1a4c`.
- `Cargo.toml` must retain `render = ["dep:earcutr", "dep:image"]`; `gpu` and `export` depend on `render`.

## Before every upstream sync / bulk update

1. Fetch the latest `main` versions of every file being replaced.
2. Reapply the local-font URLs and verify `simplex.shx` + `gbcbig.shx` remain mandatory.
3. Verify the Rust patches above are still present before committing.
4. Update files sequentially on `main`; do not create branches.
5. Run the available Cargo/WASM build and browser checks. Report any checks that could not be run; never infer build success from source inspection alone.
