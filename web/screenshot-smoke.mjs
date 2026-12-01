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
  for (const drawing of drawings) {
    const name = path.basename(drawing);
    await page.locator("#file").setInputFiles(drawing);
    await page.waitForFunction(() => {
      const status = document.querySelector("#status")?.textContent || "";
      return status.includes("已打开") || status.includes("图纸打开失败");
    }, null, { timeout: 180000 });
    const status = await page.locator("#status").textContent();
    if (!status.includes("已打开")) throw new Error(`${name}: ${status}`);
    const stats = await page.evaluate(() => window.viewerDiagnostics?.() ?? null);
    console.log(`SCENE ${name}: ${JSON.stringify(stats)}`);
    const scenePrimitives = stats ? stats.strokes + stats.fills + stats.glyphs + stats.pictures : 0;
    const gpuPrimitives = stats ? stats.gpuStrokes + stats.gpuFills + stats.gpuSurfaces : 0;
    if (!stats || scenePrimitives === 0 || gpuPrimitives === 0) {
      throw new Error(name + ": opened but scene/GPU has no drawable primitives: " + JSON.stringify(stats));
    }
    await page.waitForTimeout(1200);
    const stem = name.replace(/\.(dwg|dxf)$/i, "");
    const canvasShot = await page.locator("#canvas").screenshot();
    const png = PNG.sync.read(canvasShot);
    const background = [...png.data.slice(0, 4)];
    let changedPixels = 0;
    const colors = new Set();
    for (let i = 0; i < png.data.length; i += 4) {
      const r = png.data[i], g = png.data[i + 1], b = png.data[i + 2], a = png.data[i + 3];
      if (Math.abs(r - background[0]) + Math.abs(g - background[1]) + Math.abs(b - background[2]) + Math.abs(a - background[3]) > 24) changedPixels++;
      if (colors.size < 512) colors.add([r, g, b, a].join(","));
    }
    console.log("PIXELS " + name + ": changed=" + changedPixels + ", colors=" + colors.size + ", background=" + background.join(","));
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
  if (pageErrors.length) throw new Error(`Browser errors:\n${pageErrors.join("\n")}`);
} finally {
  await browser.close();
}
