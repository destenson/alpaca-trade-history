// Open the app in headless Chromium against Dennis's real Alpaca account, read-only, for Claude's cloud sessions.
//
// The Alpaca key is never in this script, the session or the page. It is a network secret on the cloud environment:
// the session's network proxy adds the APCA-API-KEY-ID and APCA-API-SECRET-KEY headers to requests for
// api.alpaca.markets and data.alpaca.markets after they leave the session. This script types placeholder text into the
// key form (the app needs something there to start), removes those placeholder headers from every request to Alpaca so
// the proxy's real ones are used, and aborts every request to Alpaca that isn't a GET, so nothing can place, replace or
// cancel an order.
//
// Screenshots taken with it show real account data: post them only in the private project, never commit them.
//
// As a command:  node scripts/real-account.js [--url URL] [--shot out.png] [--width 1400] [--height 900]
//   (default URL: the deployed /dev/ site; pass a local server's URL to test a local build)
// As a module:   const { openApp } = require('./scripts/real-account.js');
//                const { browser, page, blocked } = await openApp({ url });   // page is showing the report

const { chromium } = require('playwright');

const DEV_URL = 'https://destenson.github.io/alpaca-trade-history/dev/';
const isAlpaca = (url) => { try { return new URL(url).hostname.endsWith('.alpaca.markets'); } catch (_) { return false; } };
const PLACEHOLDER = 'from-network-secret';

// Read-only and placeholder-free: every request to Alpaca from this context goes out as a GET without APCA headers.
async function guardAlpaca(context, blocked = []) {
  await context.route(isAlpaca, (route) => {
    const req = route.request();
    const method = req.method();
    if (method !== 'GET' && method !== 'HEAD' && method !== 'OPTIONS') {
      const u = new URL(req.url());
      blocked.push(`${method} ${u.host}${u.pathname}`);
      console.error(`real-account: blocked ${method} ${u.host}${u.pathname} (read-only)`);
      return route.abort('blockedbyclient');
    }
    const headers = { ...req.headers() };
    for (const k of Object.keys(headers)) if (k.toLowerCase().startsWith('apca-api-')) delete headers[k];
    return route.continue({ headers });
  });
  return blocked;
}

async function openApp({ url = DEV_URL, width = 1400, height = 900, timeout = 180000 } = {}) {
  const browser = await chromium.launch();
  const context = await browser.newContext({ viewport: { width, height } });
  const blocked = [];        // methods and paths of requests that were refused (no query strings, no bodies)
  await guardAlpaca(context, blocked);
  const page = await context.newPage();
  await page.goto(url);
  await page.fill('#key', PLACEHOLDER);
  await page.fill('#secret', PLACEHOLDER);
  await page.check('input[name=env][value=live]');
  await page.click('#run');
  // the result section shows once the report is up; a failure shows in #error instead
  await page.waitForFunction(() => !document.getElementById('result').hidden || !document.getElementById('error').hidden,
    null, { timeout, polling: 500 });
  if (await page.isVisible('#error')) {
    const msg = (await page.textContent('#error')).trim();
    await browser.close();
    if (/^40[13]\b|rejected these keys/i.test(msg)) throw new Error('Alpaca refused the key: the network secret is missing or wrong on this cloud environment.');
    throw new Error(`the app stopped with an error: ${msg.slice(0, 200)}`);
  }
  return { browser, context, page, blocked };
}

module.exports = { openApp, guardAlpaca, DEV_URL };

if (require.main === module) {
  const arg = (name, dflt) => { const i = process.argv.indexOf(`--${name}`); return i > 0 ? process.argv[i + 1] : dflt; };
  (async () => {
    const { browser, page, blocked } = await openApp({ url: arg('url', DEV_URL),
      width: +arg('width', 1400), height: +arg('height', 900) });
    console.log('real-account: report loaded');
    const shot = arg('shot');
    if (shot) { await page.screenshot({ path: shot, fullPage: false }); console.log(`real-account: screenshot ${shot}`); }
    if (blocked.length) console.log(`real-account: ${blocked.length} request(s) blocked`);
    await browser.close();
  })().catch((e) => { console.error(`real-account: ${e.message}`); process.exit(1); });
}
