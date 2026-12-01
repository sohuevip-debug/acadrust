# Browser DWG/DXF viewer

This directory contains the browser-based **2D DWG/DXF drawing viewer**. It
uses Acadrust's DWG/DXF readers and the shared renderer through WebAssembly.
The web viewer is intended for viewing drawings, not editing or authoring CAD.

## Build and run

From the repository root:

```sh
cargo build --manifest-path web/Cargo.toml --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir web/pkg web/target/wasm32-unknown-unknown/debug/acadrust_wasm_viewer.wasm
python -m http.server 8000 --directory web
```

The package pins `wasm-bindgen` to the schema used by the repository's
`wasm-bindgen` CLI (0.2.121). Keep the CLI and crate versions aligned when
updating either one.

Open `http://127.0.0.1:8000/` and choose a DWG or DXF file, or drag one onto
the page. The viewer automatically resolves SHX fonts from the open
`mlightcad/cad-data` font catalog. No separate font upload is required.
The web renderer uses vector SHX/SHP glyphs; missing glyphs use the configured
fallback behavior.

The generated `web/pkg` directory is a build artifact and is ignored by git.
