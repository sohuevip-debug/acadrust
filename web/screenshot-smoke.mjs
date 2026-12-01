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
    if (!stats || (stats.strokes + stats.fills + stats.glyphs + stats.pictures + stats.gpuStrokes + stats.gpuFills + stats.gpuSurfaces) === 0) {
      throw new Error(`${name}: opened but compiled/rendered scene is empty: ${JSON.stringify(stats)}`);
    }
    await page.waitForTimeout(1200);
    const stem = name.replace(/\.(dwg|dxf)$/i, "");
    await page.screenshot({ path: `artifacts/${stem}-fit.png`, fullPage: true });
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
