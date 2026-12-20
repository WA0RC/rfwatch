// Capture the web UI with Playwright (run inside mcr.microsoft.com/playwright by scripts/screenshots.sh).
// Usage: node screenshots.cjs <out-dir> <dmr-url> [<ysf-url> [<multi-channel-url>]]
// Also checks what a screenshot can't show well: text contrast of every theme colour against the card and page
// background (WCAG AA, 4.5:1), and that no phone page scrolls sideways.
const { chromium } = require("playwright");

const [out, dmr, ysf, bed] = process.argv.slice(2);

function lum(rgb) {
  const [r, g, b] = rgb.map((c) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
const ratio = (a, b) => {
  const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
};

async function contrast(page, scheme) {
  const vars = await page.evaluate(() => {
    const cs = getComputedStyle(document.documentElement);
    const rgb = (name) => {
      const d = document.createElement("div");
      d.style.color = cs.getPropertyValue(name);
      document.body.append(d);
      const m = getComputedStyle(d).color.match(/\d+(\.\d+)?/g).slice(0, 3).map(Number);
      d.remove();
      return m;
    };
    return Object.fromEntries(["--bg", "--card", "--fg", "--muted", "--ok", "--bad", "--warn", "--accent"].map((n) => [n, rgb(n)]));
  });
  let ok = true;
  for (const fg of ["--fg", "--muted", "--ok", "--bad", "--warn", "--accent"]) {
    for (const bg of ["--card", "--bg"]) {
      const r = ratio(vars[fg], vars[bg]);
      const pass = r >= 4.5;
      ok &&= pass;
      console.log(`contrast ${scheme} ${fg} on ${bg}: ${r.toFixed(2)}${pass ? "" : "  FAIL"}`);
    }
  }
  return ok;
}

async function noSideScroll(page, name) {
  const bad = await page.evaluate(() =>
    [...document.querySelectorAll(".page, .card")]
      .map((p) => [p.getAttribute("aria-label") ?? p.className, p.scrollWidth - p.clientWidth])
      .filter(([, d]) => d > 1),
  );
  if (bad.length) console.log(`side scroll in ${name}: pages ${JSON.stringify(bad)}  FAIL`);
  return bad.length === 0;
}

(async () => {
  const browser = await chromium.launch({ args: ["--disable-dev-shm-usage"] });
  let ok = true;
  const shot = async (url, file, { width, height, scheme, page: pageNo = 0, channels = 0, fullPage = false }) => {
    const ctx = await browser.newContext({
      viewport: { width, height },
      deviceScaleFactor: width < 640 ? 2 : 1,
      colorScheme: scheme,
      reducedMotion: "reduce",
      timezoneId: "America/Chicago",
      locale: "en-US",
    });
    const page = await ctx.newPage();
    await page.goto(url);
    await page.waitForSelector(".card.heard table");
    await page.waitForSelector(".card.receiver h3");
    // The switcher shows only on a multi-channel monitor, with one link per channel.
    const links = await page.getByRole("navigation", { name: "Channels" }).getByRole("link").count();
    if (links !== channels) {
      console.log(`${file}: ${links} channel links, expected ${channels}  FAIL`);
      ok = false;
    }
    if (pageNo > 0) {
      await page.getByRole("navigation", { name: "Pages" }).getByRole("button").nth(pageNo).click();
    }
    await page.waitForTimeout(800);
    ok = (await noSideScroll(page, file)) && ok;
    await page.screenshot({ path: `${out}/${file}.png`, fullPage });
    console.log(`wrote ${file}.png`);
    if (pageNo === 0 && width >= 640) ok = (await contrast(page, scheme)) && ok;
    await ctx.close();
  };
  await shot(dmr, "dashboard-desktop", { width: 1280, height: 800, scheme: "dark" });
  await shot(dmr, "dashboard-desktop-light", { width: 1280, height: 800, scheme: "light" });
  await shot(dmr, "dashboard-mobile", { width: 390, height: 844, scheme: "dark" });
  await shot(dmr, "dashboard-mobile-heard", { width: 390, height: 844, scheme: "dark", page: 1 });
  await shot(dmr, "dashboard-mobile-receiver", { width: 390, height: 844, scheme: "light", page: 2 });
  if (ysf) await shot(ysf, "dashboard-mobile-heard-ysf", { width: 390, height: 844, scheme: "light", page: 1 });
  if (bed) {
    const two = `${bed}?channel=ferro-2w`;
    // The channel switcher row pushes the right column past 800 px: capture the whole page so no card is cut off.
    const full = { width: 1280, height: 800, channels: 3, fullPage: true };
    await shot(two, "dashboard-desktop-multichannel", { ...full, scheme: "dark" });
    await shot(two, "dashboard-desktop-multichannel-light", { ...full, scheme: "light" });
    await shot(two, "dashboard-mobile-multichannel", { width: 390, height: 844, scheme: "dark", channels: 3 });
    await shot(bed, "dashboard-mobile-multichannel-heard", { width: 390, height: 844, scheme: "light", page: 1, channels: 3 });
  }
  await browser.close();
  if (!ok) process.exit(1);
})();
