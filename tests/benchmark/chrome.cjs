// Only drive our own isolated profile. All browsing stays on loopback.
const { chromium } = require('playwright-core');
const { BENCH_W, BENCH_H, BENCH_URL, BENCH_PROFILE, BENCH_TITLE } = process.env;
(async () => {
  const context = await chromium.launchPersistentContext(BENCH_PROFILE, {
    headless: false, chromiumSandbox: true,
    executablePath: process.env.CHROME || '/opt/google/chrome/chrome',
    locale: 'zh-CN', viewport: {width: 1200, height: +BENCH_H},
    args: ['--ozone-platform=x11', '--disable-background-networking', '--no-first-run',
           '--window-position=0,0', '--window-size=' + BENCH_W + ',' + (+BENCH_H + 100)],
  });
  try {
    const page = context.pages()[0];
    await page.route('**/*', r => r.request().url().startsWith('http://127.0.0.1:') ? r.continue() : r.abort());
    await page.goto(BENCH_URL);
    const click = text => page.getByText(text, {exact:true}).first().click({timeout:12000});
    await page.getByText('工作区', {exact:true}).first().waitFor({timeout:20000});
    await page.waitForTimeout(900);
    if (await page.getByText('继续', {exact:true}).first().isVisible()) await click('继续');
    await page.waitForTimeout(1200);
    if (!await page.getByText(BENCH_TITLE,{exact:true}).first().isVisible()) await click("未分组");
    await click(BENCH_TITLE);
    await page.setViewportSize({width:+BENCH_W, height:+BENCH_H});
    await page.getByText(/history_999_5.json/).last().waitFor({timeout:20000});
    const info = await page.evaluate(() => [innerWidth, innerHeight, outerWidth, outerHeight, devicePixelRatio,
      ...[...document.querySelectorAll('*')].filter(e=>e.clientHeight>150 && e.scrollHeight>e.clientHeight+10)
        .map(e=>[e.tagName,e.clientHeight,e.scrollHeight,e.scrollTop])]);
    console.log(JSON.stringify(info));
    for await (const _ of process.stdin) {}
  } finally {
    await context.close();
  }
})().catch(e => {console.error(e.message.replace(/token=\S+/g,'…').slice(-600));process.exitCode=1});
