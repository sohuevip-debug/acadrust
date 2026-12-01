/**
 * Browser-side CAD font catalog loader.
 *
 * The renderer remains Rust/WASM: this module only resolves CAD style names
 * through cad-data's fonts.json, downloads SHX and TrueType resources, and registers their
 * bytes before the Rust scene is compiled.
 *
 * The loader follows the useful FontLoader/FontManager split from
 * @mlightcad/mtext-renderer: one shared catalog request, alias lookup,
 * per-file in-flight request deduplication, and one registration per viewer.
 */

const DEFAULT_SHX_FONTS = ["simplex.shx", "gbcbig.shx", "hztxt.shx", "hztxt2.shx"];
const FONT_EXTENSIONS = /\.(shx|shp|ttf|ttc|otf|woff|woff2)$/i;

function basename(value) {
  return String(value || "")
    .replaceAll("\\", "/")
    .split("/")
    .pop()
    .trim()
    .toLowerCase();
}

function fontKey(value) {
  return basename(value)
    .replace(FONT_EXTENSIONS, "")
    .replace(/[\\s_-]+/g, "")
    .toLowerCase();
}

function styleFontNames(flatStyles) {
  const names = new Set(DEFAULT_SHX_FONTS);
  // text_style_info records are [styleName, fontFile, trueTypeFont,
  // bigFontFile, isShapeFile]. Keep this in sync with Viewer.text_style_info.
  for (let i = 0; i + 4 < flatStyles.length; i += 5) {
    for (const value of [flatStyles[i + 1], flatStyles[i + 2], flatStyles[i + 3]]) {
      const file = basename(value);
      if (file && (!file.includes(".") || FONT_EXTENSIONS.test(file))) {
        names.add(file);
      }
    }
  }
  return names;
}

export class CadFontLoader {
  constructor({
    indexUrl = "./fonts/fonts.json",
    baseUrl = "./fonts/",
    fetchImpl = (...args) => fetch(...args),
  } = {}) {
    this.indexUrl = indexUrl;
    this.baseUrl = baseUrl;
    this.fetchImpl = fetchImpl;
    this.catalogPromise = null;
    this.filePromises = new Map();
    this.registeredByViewer = new WeakMap();
  }

  async loadCatalog() {
    if (!this.catalogPromise) {
      const pending = this.fetchImpl(this.indexUrl)
        .then((response) => {
          if (!response.ok) throw new Error(`font index HTTP ${response.status}`);
          return response.json();
        })
        .then((items) => {
          if (!Array.isArray(items)) throw new Error("font index must be an array");
          const byName = new Map();
          for (const item of items) {
            if (!item || typeof item.file !== "string") continue;
            const extension = item.file.toLowerCase().split(".").pop();
            const supportedType = ["shx", "mesh", "ttf", "truetype"].includes(
              String(item.type || "").toLowerCase()
            );
            const supportedExtension = ["shx", "shp", "ttf", "ttc", "otf", "woff", "woff2"].includes(extension);
            if (!supportedType && !supportedExtension) continue;
            for (const alias of [item.file, ...(Array.isArray(item.name) ? item.name : [])]) {
              const key = fontKey(alias);
              if (key && !byName.has(key)) byName.set(key, item);
            }
          }
          return byName;
        })
        .catch((error) => {
          if (this.catalogPromise === pending) this.catalogPromise = null;
          throw error;
        });
      this.catalogPromise = pending;
    }
    return this.catalogPromise;
  }

  async loadFile(entry) {
    const key = basename(entry.file);
    if (!this.filePromises.has(key)) {
      const pending = this.fetchImpl(this.baseUrl + encodeURIComponent(entry.file))
        .then((response) => {
          if (!response.ok) throw new Error(`font HTTP ${response.status}: ${entry.file}`);
          return response.arrayBuffer();
        })
        .then((buffer) => {
          if (!buffer.byteLength) throw new Error(`empty font file: ${entry.file}`);
          return new Uint8Array(buffer);
        })
        .catch((error) => {
          if (this.filePromises.get(key) === pending) this.filePromises.delete(key);
          throw error;
        });
      this.filePromises.set(key, pending);
    }
    return this.filePromises.get(key);
  }

  async install(viewer) {
    if (!viewer) throw new TypeError("viewer is required");
    const registered = this.registeredByViewer.get(viewer) || new Set();
    this.registeredByViewer.set(viewer, registered);

    const requested = styleFontNames(viewer.text_style_info());
    let catalog;
    try {
      catalog = await this.loadCatalog();
    } catch (error) {
      console.warn("CAD font catalog unavailable; using built-in stroke fallback.", error);
      return { loaded: 0, missing: [...requested], failed: [] };
    }

    const files = new Map();
    const missing = [];
    for (const name of requested) {
      const entry = catalog.get(fontKey(name));
      if (!entry) {
        missing.push(name);
        continue;
      }
      const key = basename(entry.file);
      if (!files.has(key)) files.set(key, { entry, aliases: new Set() });
      // Only register aliases requested by this drawing. The catalog may
      // contain ambiguous aliases shared by multiple font files.
      files.get(key).aliases.add(name);
    }

    const results = await Promise.all([...files.values()].map(async (item) => {
      const key = basename(item.entry.file);
      if (registered.has(key)) return { ...item, alreadyRegistered: true };
      try {
        return { ...item, bytes: await this.loadFile(item.entry) };
      } catch (error) {
        console.warn(`Unable to load CAD font ${item.entry.file}`, error);
        return { ...item, error };
      }
    }));

    let loaded = 0;
    const failed = [];
    for (const result of results) {
      const fileKey = basename(result.entry.file);
      if (result.alreadyRegistered) continue;
      if (result.error || !result.bytes) {
        failed.push(result.entry.file);
        continue;
      }
      const encoding = result.entry.encoding || "";
      // Store the binary once; aliases are names only and resolve in Rust.
      viewer.add_font_resource(result.entry.file, result.bytes, encoding);
      for (const alias of result.aliases) {
        // Register every alias: JS lookup keys ignore spaces/underscores, but
        // Rust resolves aliases by exact case-insensitive filename/stem.
        viewer.add_font_alias(alias, result.entry.file);
      }
      registered.add(fileKey);
      loaded++;
    }

    // Register the complete font set before compiling the first visible frame.
    if (loaded) viewer.apply_font_resources();
    return { loaded, missing, failed };
  }
}

const defaultLoader = new CadFontLoader();

export function installAutomaticFonts(viewer) {
  return defaultLoader.install(viewer);
}
