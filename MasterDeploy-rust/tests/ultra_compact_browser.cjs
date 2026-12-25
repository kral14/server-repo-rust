/**
 * MasterDeploy — Ultra Compact UI Brauzer Reqressiya & Ölçmə Testi
 * İstifadə:
 *   node tests/ultra_compact_browser.cjs --phase before
 *   node tests/ultra_compact_browser.cjs --phase after
 */
const fs = require("fs");
const path = require("path");
const http = require("http");
const crypto = require("crypto");
const { spawn } = require("child_process");

function loadPuppeteer() {
  const candidates = [
    process.env.PUPPETEER_PATH,
    "puppeteer-core",
    "puppeteer",
    path.resolve(__dirname, "../../../codeneuron/node_modules/puppeteer-core"),
    path.resolve(__dirname, "../../../../codeneuron/node_modules/puppeteer-core"),
  ].filter(Boolean);
  for (const m of candidates) {
    try { return require(m); } catch (_) {}
  }
  throw new Error("puppeteer-core tapılmadı (PUPPETEER_PATH təyin edin).");
}

function findBrowser() {
  const candidates = [
    process.env.CHROME_PATH,
    process.env.BROWSER_PATH,
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
  ].filter(Boolean);
  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }
  throw new Error("Chrome/Edge tapılmadı.");
}

const ROOT = path.resolve(__dirname, "..");
const PHASE = process.argv.includes("--phase")
  ? process.argv[process.argv.indexOf("--phase") + 1]
  : "after";
const OUT_DIR = path.resolve(ROOT, "..", "proofs", "ultra-compact");
const PORT = Number(process.env.UC_PORT || 15411);
const BASE = `http://127.0.0.1:${PORT}/`;
const TOKEN = "uc-test-token-" + crypto.randomUUID().slice(0, 8);
const PASS = "Uc!Test9" + crypto.randomUUID().slice(0, 8);

const VIEWPORTS = [
  { name: "1920x1080", width: 1920, height: 1080 },
  { name: "1440x900", width: 1440, height: 900 },
  { name: "1366x768", width: 1366, height: 768 },
  { name: "1280x720", width: 1280, height: 720 },
  { name: "768x1024", width: 768, height: 1024 },
  { name: "390x844", width: 390, height: 844 },
  { name: "360x800", width: 360, height: 800 },
  { name: "320x640", width: 320, height: 640 },
];

const wait = (ms) => new Promise((r) => setTimeout(r, ms));

function waitHttp(url, timeoutMs = 15000) {
  const start = Date.now();
  return new Promise((resolve, reject) => {
    const attempt = () => {
      const req = http.get(url, (res) => {
        res.resume();
        resolve();
      });
      req.on("error", () => {
        if (Date.now() - start > timeoutMs) reject(new Error("Server hazır olmadı: " + url));
        else setTimeout(attempt, 250);
      });
    };
    attempt();
  });
}

async function seedMockApi(page) {
  const server = {
    id: "srv-uc-1",
    name: "oracle-fra-1",
    ip: "192.0.2.25",
    ssh_user: "ubuntu",
    ssh_key_id: null,
    host_key_status: "trusted",
    created_at: "2026-12-01 10:00:00",
    updated_at: "2026-12-24 10:00:00",
  };
  let app = {
    id: "app-uc-1",
    name: "my-docker-service",
    repo_url: "https://github.com/masterdeploy/my-docker-service.git",
    branch: "main",
    port: 8080,
    server_id: "srv-uc-1",
    status: "running",
    runtime_status: "running",
    runtime_checked_at: "2026-12-24 23:40:00",
    runtime_latency_ms: 42,
    runtime_freshness: "fresh",
    deploy_type: "git",
    registry_image: null,
    build_pack_type: "dockerfile",
    build_command: "npm run build",
    run_command: "npm start",
    dockerfile_path: "Dockerfile",
    entrypoint: "/bin/sh",
    command: "-c 'node server.js'",
    target: "prod",
    work_dir: "/app",
    privileged: 0,
    memory_limit: "512m",
    cpu_limit: 0.5,
    auto_deploy_enabled: 1,
    auto_deploy_interval: 15,
    auto_deploy_timeout: 10,
    last_auto_deploy_check: "2026-12-24 23:40:00",
    env_vars: "DATABASE_URL=postgres://demo:placeholder@db:5432/app\nPORT=8080\nNODE_ENV=production\nAPI_SECRET=demo_placeholder",
    created_at: "2026-12-01 10:00:00",
    updated_at: "2026-12-24 10:00:00",
  };

  await page.setRequestInterception(true);
  page.on("request", (req) => {
    const u = new URL(req.url());
    const p = u.pathname;
    const m = req.method();
    if (!req.url().startsWith(BASE)) {
      return req.abort();
    }
    if (p === "/api/auth/status") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify({ configured: true, authenticated: true, username: "admin" }) });
    }
    if (p === "/api/servers" && m === "GET") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify([server]) });
    }
    if (p === "/api/servers/srv-uc-1" && m === "GET") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify(server) });
    }
    if (p === "/api/servers/srv-uc-1/stats") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify({ total_ram_mb: 1024, used_ram_mb: 612, ram_percent: 60, cores: 1, cpu_percent: 38 }) });
    }
    if (p === "/api/applications" && m === "GET") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify([app]) });
    }
    if (p === "/api/applications/app-uc-1" && m === "GET") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify(app) });
    }
    if (p === "/api/applications/app-uc-1" && m === "PUT") {
      const body = JSON.parse(req.postData() || "{}");
      app = { ...app, ...body };
      return req.respond({ status: 200, contentType: "application/json", body: "true" });
    }
    if (p.includes("/deployments")) {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify([
        { id: "d1", status: "success", commit_hash: "a4f91c2", created_at: "2026-12-24 23:30:00", trigger_type: "auto" },
        { id: "d2", status: "success", commit_hash: "8d21e0b", created_at: "2026-12-24 20:15:00", trigger_type: "manual" },
      ]) });
    }
    if (p === "/api/public-gateway" || p.startsWith("/api/gateways")) {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify({ routes: [], enabled: true, domains: ["demo.example.invalid"] }) });
    }
    if (p === "/api/version") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify({ version: "1.0.187" }) });
    }
    if (p === "/api/github-token") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify({ token: "" }) });
    }
    if (p.startsWith("/api/activity-logs") || p.startsWith("/api/ssh-keys")) {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify([]) });
    }
    return req.continue();
  });
}

async function run() {
  fs.mkdirSync(OUT_DIR, { recursive: true });
  const exe = process.env.MASTERDEPLOY_BIN_PATH || path.join(ROOT, "target", "debug", "masterdeploy-rust.exe");
  if (!fs.existsSync(exe)) throw new Error("Binary tapılmadı: " + exe);

  const tmpDb = path.join(OUT_DIR, `tmp-${PHASE}.db`);
  for (const suffix of ["", "-wal", "-shm"]) {
    try { fs.unlinkSync(tmpDb + suffix); } catch (_) {}
  }

  const server = spawn(exe, [], {
    cwd: ROOT,
    env: {
      ...process.env,
      PORT: String(PORT),
      DATABASE_URL: tmpDb,
      MASTERDEPLOY_BOOTSTRAP_TOKEN: TOKEN,
    },
    stdio: "ignore",
  });

  const puppeteer = loadPuppeteer();
  let browser;
  const pageErrors = [];
  const consoleErrors = [];

  try {
    await waitHttp(`${BASE}api/auth/status`);
    browser = await puppeteer.launch({
      executablePath: findBrowser(),
      headless: true,
      args: ["--no-sandbox", "--disable-setuid-sandbox", "--disable-gpu"],
    });
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    page.on("requestfailed", r=>console.log("failed",new URL(r.url()).hostname,r.resourceType()));
    page.on("pageerror", (e) => pageErrors.push(e.message));
    page.on("console", (m) => { if (m.type() === "error") consoleErrors.push(m.text()); });

    // Real auth bypass yerine mock intercept ilə təmiz UI ölçməsi (session cookie serverə getmir)
    // İlk öncə real dashboard HTML almaq üçün real setup edirik
    await page.setViewport({ width: 1440, height: 900 });
    await page.goto(BASE, { waitUntil: "domcontentloaded" });
    await page.waitForSelector("#setup-token", { visible: true });
    await page.type("#setup-token", TOKEN);
    await page.type("#setup-password", PASS);
    await page.click("#setup-btn");
    await page.waitForSelector("#md-dashboard-page", { visible: true });

    await seedMockApi(page);
    await page.goto(BASE, { waitUntil: "domcontentloaded" });
    await page.waitForSelector("#md-dashboard-page", { visible: true });
    await page.evaluate(() => openAppDetails("app-uc-1", true));
    await page.waitForSelector("#tab-app-details.active[data-rendered-project='app-uc-1']", { visible: true });
    await wait(250);

    const metrics = { phase: PHASE, sections: {}, viewports: {}, checks: {} };

    // Ümumi + Gateway bağlı və açıq
    await page.setViewport({ width: 1366, height: 768 });
    await wait(150);
    await page.screenshot({ path: path.join(OUT_DIR, `${PHASE}-1366-overview.png`) });
    metrics.sections.overviewHeaderH = await page.$eval(".app-detail-header-v2", (el) => Math.round(el.getBoundingClientRect().height));
    await page.click("#gateway-panel > summary");
    await wait(150);
    await page.screenshot({ path: path.join(OUT_DIR, `${PHASE}-1366-gateway.png`) });
    metrics.sections.gatewayH = await page.$eval("#gateway-panel", (el) => Math.round(el.getBoundingClientRect().height));

    // Sazlamalar: 5 bölmə ölçmələri (1366x768)
    await page.click('.subtab-btn[data-subtab="settings"]');
    await wait(200);
    const navButtons = await page.$$(".sv-nav button[aria-controls]");
    const names = ["source", "builder", "env", "resources", "autodeploy"];
    for (let i = 0; i < Math.min(navButtons.length, 5); i++) {
      await navButtons[i].click();
      await wait(120);
      const m = await page.evaluate(() => {
        const panel = document.querySelector("#subtab-settings .accordion-section:not([style*='display: none'])") ||
                      [...document.querySelectorAll("#subtab-settings .accordion-section")].find((el) => el.getBoundingClientRect().height > 0);
        const content = panel?.querySelector(".accordion-content");
        const scroller = document.getElementById("subtab-settings");
        const nav = document.querySelector(".sv-nav");
        const footer = document.querySelector(".sv-footer");
        const sampleInput = content?.querySelector("input:not([type=checkbox]), select");
        const sampleBtn = content?.querySelector("button");
        const envList = document.getElementById("settings-env-vars-container");
        return {
          panelH: panel ? Math.round(panel.getBoundingClientRect().height) : 0,
          contentH: content ? Math.round(content.getBoundingClientRect().height) : 0,
          navW: nav ? Math.round(nav.getBoundingClientRect().width) : 0,
          footerVisible: footer ? footer.getBoundingClientRect().height > 0 : false,
          footerH: footer ? Math.round(footer.getBoundingClientRect().height) : 0,
          inputH: sampleInput ? Math.round(sampleInput.getBoundingClientRect().height) : 0,
          btnH: sampleBtn ? Math.round(sampleBtn.getBoundingClientRect().height) : 0,
          needsScroll: scroller ? scroller.scrollHeight > scroller.clientHeight + 2 : false,
          scrollHeight: scroller ? scroller.scrollHeight : 0,
          clientHeight: scroller ? scroller.clientHeight : 0,
          envOverflowX: envList ? envList.scrollWidth - envList.clientWidth : 0,
        };
      });
      metrics.sections[names[i]] = m;
      await page.screenshot({ path: path.join(OUT_DIR, `${PHASE}-1366-${names[i]}.png`) });
    }

    // Qurucu Buildpack ölçməsi də
    await navButtons[1].click();
    await wait(100);
    await page.click("#settings-bp-btn");
    await wait(100);
    metrics.sections.builderBuildpackH = await page.evaluate(() => {
      const panel = [...document.querySelectorAll("#subtab-settings .accordion-section")].find((el) => el.getBoundingClientRect().height > 0);
      return panel ? Math.round(panel.getBoundingClientRect().height) : 0;
    });
    await page.click("#settings-df-btn");
    await wait(80);

    // Dirty save bar görünürlük yoxlaması (after üçün)
    await navButtons[0].click();
    await wait(80);
    await page.$eval("#settings-work-dir", (el) => { el.value = "/src-compact"; el.dispatchEvent(new Event("input", { bubbles: true })); });
    await wait(100);
    metrics.checks.dirtyFooterVisible = await page.evaluate(() => {
      const f = document.querySelector(".sv-footer");
      return f ? f.getBoundingClientRect().height > 0 : false;
    });
    // Reset
    await page.click(".sv-reset");
    await wait(150);
    metrics.checks.cleanFooterVisible = await page.evaluate(() => {
      const f = document.querySelector(".sv-footer");
      return f ? f.getBoundingClientRect().height > 0 : false;
    });

    // Loqlar
    await page.click('.subtab-btn[data-subtab="logs"]');
    await wait(180);
    await page.screenshot({ path: path.join(OUT_DIR, `${PHASE}-1366-logs.png`) });
    metrics.sections.logsToolbarH = await page.evaluate(() => {
      const el = document.querySelector(".logs-tabs-container");
      return el ? Math.round(el.getBoundingClientRect().height) : 0;
    });

    // 6 ekran ölçüsündə overflow & skrinşot (Sazlamalar -> Qurucu)
    await page.click('.subtab-btn[data-subtab="settings"]');
    await wait(120);
    await (await page.$$(".sv-nav button[aria-controls]"))[1].click();
    await wait(100);
    // Açılıb-yığılan sol menyu yoxlaması
    await page.click(".sv-nav-toggle");
    await wait(200);
    metrics.checks.navCollapsedW = await page.$eval(".sv-nav", (el) => Math.round(el.getBoundingClientRect().width));
    await page.screenshot({ path: path.join(OUT_DIR, `${PHASE}-1366-nav-collapsed.png`) });
    await page.click(".sv-nav-toggle");
    await wait(200);
    metrics.checks.navExpandedW = await page.$eval(".sv-nav", (el) => Math.round(el.getBoundingClientRect().width));

    const overflowIssues = [];
    for (const vp of VIEWPORTS) {
      await page.setViewport({ width: vp.width, height: vp.height });
      await wait(120);
      const ov = await page.evaluate(() => {
        const docOv = document.documentElement.scrollWidth - document.documentElement.clientWidth;
        const tab = document.getElementById("subtab-settings");
        const tabOv = tab ? tab.scrollWidth - tab.clientWidth : 0;
        const actions = document.querySelector("#tab-app-details .header-actions");
        const clipped = [...actions.querySelectorAll(".hbtn")].filter(btn => {
          const rect = btn.getBoundingClientRect();
          const bounds = actions.getBoundingClientRect();
          return rect.width && (rect.left < bounds.left - 1 || rect.right > bounds.right + 1);
        }).map(btn => btn.id || btn.title);
        const builderH = Math.round(document.querySelector("#settings-builder-content").parentElement.getBoundingClientRect().height);
        return { docOv, tabOv, clipped, builderH };
      });
      metrics.viewports[vp.name] = ov;
      if (ov.clipped.length || ov.docOv > 1 || ov.tabOv > 1) overflowIssues.push(`${vp.name}: doc+${ov.docOv} tab+${ov.tabOv}`);
      if (vp.width === 1440 || vp.width === 768 || vp.width <= 390 || vp.width === 1920 || vp.width === 1280) {
        await page.screenshot({ path: path.join(OUT_DIR, `${PHASE}-vp-${vp.name}-builder.png`) });
      }
    }
    metrics.checks.overflowIssues = overflowIssues;
    metrics.checks.consoleErrors = consoleErrors;
    metrics.checks.pageErrors = pageErrors;

    fs.writeFileSync(path.join(OUT_DIR, `metrics-${PHASE}.json`), JSON.stringify(metrics, null, 2), "utf8");
    console.log(JSON.stringify(metrics.viewports));
    if (overflowIssues.length || pageErrors.length || !metrics.checks.dirtyFooterVisible || metrics.checks.cleanFooterVisible) process.exitCode = 1;
  } finally {
    if (browser) await browser.close();
    server.kill();
    await wait(300);
    for (const suffix of ["", "-wal", "-shm"]) {
      try { fs.unlinkSync(tmpDb + suffix); } catch (_) {}
    }
  }
}

run().catch((e) => {
  console.error("FATAL:", e);
  process.exit(1);
});
