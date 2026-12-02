import { chromium } from "playwright";
import { mkdir } from "node:fs/promises";
import { PNG } from "pngjs";
import path from "node:path";

// Capture both overview and magnified detail from the real WebGPU canvas.
const drawings = process.argv.slice(2);
if (!drawings.length) throw new Error("Pass one or more DWG/DXF paths.");
await mkdir("artifacts", { recursive: true });

const browser = await chromium.launch({
  headless: true,
  args: [
    "--no-sandbox",
    "--disable-dev-shm-usage",
    "--enable-unsafe-webgpu",
    "--enable-unsafe-swiftshader",
    "--use-angle=swiftshader",
    "--enable-features=Vulkan",
  ],
});
const page = await browser.newPage({ viewport: { width: 1600, height: 1000 }, deviceScaleFactor: 1 });
const pageErrors = [];
page.on("pageerror", error => pageErrors.push(error.message));
page.on("console", message => {
  if (message.type() === "error") pageErrors.push(message.text());
});

try {
  await page.goto(process.env.VIEWER_URL || "http://127.0.0.1:8000/", { waitUntil: "networkidle" });
  const gpuEnvironment = await page.evaluate(async () => {
    const canvas = document.querySelector("#canvas");
    const rect = canvas.getBoundingClientRect();
    let adapter = null;
    let adapterError = null;
    try {
      const gpuAdapter = await navigator.gpu?.requestAdapter();
      if (gpuAdapter) {
        const info = await gpuAdapter.requestAdapterInfo();
        adapter = { vendor: info.vendor, architecture: info.architecture, device: info.device, description: info.description, features: [...gpuAdapter.features] };
      } else adapterError = "requestAdapter returned null";
    } catch (error) { adapterError = String(error); }
    return { webgpu: !!navigator.gpu, adapter, adapterError, canvas: { width: canvas.width, height: canvas.height, cssWidth: rect.width, cssHeight: rect.height, dpr: devicePixelRatio } };
  });
  console.log("WEBGPU ENV " + JSON.stringify(gpuEnvironment));
  for (const drawing of drawings) {
    const name = path.basename(drawing);
    console.log(`OPEN ${name}`);
    await page.locator("#file").setInputFiles(drawing);
    const deadline = Date.now() + 180000;
    let lastStatus = "";
    let lastReportAt = 0;
    let status = "";
    while (Date.now() < deadline) {
      status = (await page.locator("#status").textContent()) || "";
      if (status !== lastStatus) {
        console.log(`STATE ${name}: ${status}`);
        lastStatus = status;
        lastReportAt = Date.now();
      } else if (Date.now() - lastReportAt >= 10000) {
        console.log(`WAIT ${name}: ${status}`);
        lastReportAt = Date.now();
      }
      if (status.includes("已打开") || status.includes("图纸打开失败")) break;
      await page.waitForTimeout(1000);
    }
    if (!status.includes("已打开") && !status.includes("图纸打开失败")) {
      throw new Error(`${name}: viewer timed out; current status="${status}"; browserErrors=${JSON.stringify(pageErrors)}`);
    }
    if (!status.includes("已打开")) throw new Error(`${name}: ${status}`);
    const stats = await page.evaluate(() => ({ ...(window.viewerDiagnostics?.() ?? {}), canvas: (() => { const c=document.querySelector("#canvas"),r=c.getBoundingClientRect(); return {width:c.width,height:c.height,cssWidth:r.width,cssHeight:r.height,dpr:devicePixelRatio}; })() }));
    console.log(`SCENE ${name}: ${JSON.stringify(stats)}`);

    // block-color.dxf is the Chinese BigFont acceptance drawing. A non-empty
    // canvas is not enough: the old smoke test could pass while every CJK
    // character fell back to '?'. font_resource_report is a flat sequence of
    // [name, bytes, shapes, sampleHits, status] records.
    if (name.toLowerCase() === "block-color.dxf") {
      const fonts = [];
      const report = Array.isArray(stats?.fonts) ? stats.fonts : [];
      for (let i = 0; i + 4 < report.length; i += 5) {
        fonts.push({
          name: String(report[i]),
          shapes: Number(report[i + 2]),
          sampleHits: Number(report[i + 3]),
          status: String(report[i + 4]),
        });
      }
      const bigFonts = fonts.filter(font => /gbcbig|hztxt/i.test(font.name));
      const usableBigFont = bigFonts.some(font =>
        font.status === "parsed" && font.shapes > 0 && font.sampleHits > 0
      );
      console.log("BIGFONT COVERAGE " + JSON.stringify(bigFonts));
      // SHX characters are expanded into vector strokes during compilation,
      // so scene.glyphs is expected to be zero for this renderer path.
      // Verify BigFont lookup coverage and that those strokes reached the GPU.
      if (!usableBigFont || !(stats.gpuStrokes > 0)) {
        throw new Error(
          "block-color.dxf: Chinese BigFont did not produce GPU vector strokes: " +
          JSON.stringify({ bigFonts, gpuStrokes: stats?.gpuStrokes, fonts: report })
        );
      }
    }

    const scenePrimitives = stats ? stats.strokes + stats.fills + stats.glyphs + stats.pictures : 0;
    const gpuPrimitives = stats ? stats.gpuStrokes + stats.gpuFills + stats.gpuSurfaces : 0;
    if (!stats || scenePrimitives === 0 || gpuPrimitives === 0) {
      throw new Error(name + ": opened but scene/GPU has no drawable primitives: " + JSON.stringify(stats));
    }
    await page.waitForTimeout(1200);
    const stem = name.replace(/\.(dwg|dxf)$/i, "");
    // Hide DOM overlays before capture: Playwright element screenshots are
    // compositor captures and can include fixed-position siblings above canvas.
    await page.addStyleTag({ content: `
      #status, #measure-overlay, #layers, #properties, #view-options,
      #bottom-toolbar, #file, body::after { display: none !important; }
      html, body { background: #ff00ff !important; }
      #canvas { position: fixed !important; inset: 0 !important; z-index: 2147483647 !important; }
    ` });
    const canvasShot = await page.locator("#canvas").screenshot({ path: `artifacts/${stem}-canvas.png` });
    const png = PNG.sync.read(canvasShot);
    const background = [...png.data.slice(0, 4)];
    let changedPixels = 0;
    let minX = png.width, minY = png.height, maxX = -1, maxY = -1;
    const colors = new Set();
    for (let i = 0; i < png.data.length; i += 4) {
      const r = png.data[i], g = png.data[i + 1], b = png.data[i + 2], a = png.data[i + 3];
      if (Math.abs(r - background[0]) + Math.abs(g - background[1]) + Math.abs(b - background[2]) + Math.abs(a - background[3]) > 24) {
        changedPixels++;
        const x = (i / 4) % png.width, y = Math.floor(i / 4 / png.width);
        minX = Math.min(minX, x); minY = Math.min(minY, y); maxX = Math.max(maxX, x); maxY = Math.max(maxY, y);
      }
      if (colors.size < 512) colors.add([r, g, b, a].join(","));
    }
    console.log("PIXELS " + name + ": " + png.width + "x" + png.height + ", changed=" + changedPixels + ", bbox=" + [minX,minY,maxX,maxY].join(",") + ", colors=" + colors.size + ", background=" + background.join(","));
    if (changedPixels < 20 || colors.size < 2) {
      throw new Error(name + ": GPU buffers exist but canvas screenshot is blank: changedPixels=" + changedPixels + ", colors=" + colors.size);
    }
    await page.screenshot({ path: "artifacts/" + stem + "-fit.png", fullPage: true });
    await page.mouse.move(800, 500);
    await page.mouse.wheel(0, -360);
    await page.waitForTimeout(500);
    await page.screenshot({ path: `artifacts/${stem}-zoom.png`, fullPage: true });
    console.log(`PASS ${name}: ${status}`);
  }
  if (pageErrors.length) { console.error("BROWSER ERRORS " + JSON.stringify(pageErrors)); throw new Error(`Browser errors:\n${pageErrors.join("\n")}`); }
} finally {
  await browser.close();
}
