// Craft Hub – browser smoke test of the WebAssembly site with mocked GitHub.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

// Private browser contexts and mocked GitHub only. Run after serving dist/web.
// PLAYWRIGHT_MODULE may point to an existing playwright or playwright-core module.
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const address = process.env.CRAFT_HUB_WEB_URL || 'http://127.0.0.1:8768/';
const output = process.env.CRAFT_HUB_WEB_TEST_OUTPUT || '/tmp/craft-hub-web-test';
const cacheKey = 'craft-hub.web.catalog.v1';
const prefsKey = 'craft-hub.web.preferences.v1';
const ids = ['photocraft','vectorcraft','pdfcraft','effectcraft','cadcraft','artcraft','lightcraft','filmcraft','deckcraft','soundcraft','wordcraft','gridcraft','designcraft','artcraftx','figcraft','materialcraft','texturecraft'];

class HubPage {
  constructor(page) { this.page = page; this.canvas = page.getByLabel('Craft Hub application catalog'); }
  async open() { await this.page.goto(address); await this.ready(); }
  async ready() {
    await this.canvas.waitFor({state:'visible'});
    await this.page.getByRole('status').waitFor({state:'detached'});
  }
  async cached(predicate, argument) {
    await this.page.waitForFunction(({key,source,argument}) => {
      const cache = JSON.parse(localStorage.getItem(key) || 'null');
      return cache && new Function('cache','argument',`return (${source})(cache,argument)`)(cache,argument);
    }, {key:cacheKey,source:predicate.toString(),argument});
  }
  async cache() { return this.page.evaluate(key => JSON.parse(localStorage.getItem(key)), cacheKey); }
  async refresh() {
    // egui is canvas-rendered: no DOM button locator exists. Coordinates are
    // relative to the labelled canvas and verified by the resulting requests.
    await this.canvas.click({position:{x:288,y:40}});
  }
  async screenshot(name) { await this.page.screenshot({path:path.join(output,name),fullPage:true}); }
}

async function contextFor(browser, language, appearance, viewport={width:1340,height:890}) {
  const context = await browser.newContext({viewport,deviceScaleFactor:1});
  await context.tracing.start({screenshots:true,snapshots:true});
  await context.addInitScript(({key,language,appearance}) => {
    if (!localStorage.getItem(key)) localStorage.setItem(key,JSON.stringify({language,appearance}));
    const realNow=Date.now;
    window.craftTestClockOffset=0;
    Date.now=()=>realNow()+window.craftTestClockOffset;
  }, {key:prefsKey,language,appearance});
  let generation=0, limited=false, calls=0;
  const requests=[];
  await context.route('https://api.github.com/**', async route => {
    calls++;
    const url=new URL(route.request().url());
    requests.push(url);
    const id=url.pathname.split('/')[3];
    assert(ids.includes(id),`Unexpected API request: ${url}`);
    const latest=url.pathname.endsWith('/latest');
    if(!latest) assert(['30','100'].includes(url.searchParams.get('per_page')));
    if(limited) return route.fulfill({status:403,contentType:'application/json',body:JSON.stringify({message:'API rate limit exceeded'})});
    const version=id==='photocraft' ? `0.5.${generation}` : '0.5.0';
    const tag=`v${version}`, name=`${id}-${version}-linux-x86_64.AppImage`;
    const record={
      tag_name:tag,name:`${id} ${tag}`,draft:false,prerelease:false,published_at:'2026-10-08T12:00:00Z',body:'Offline browser smoke fixture',html_url:`https://github.com/storytold/${id}/releases/tag/${tag}`,
      assets:[{name,browser_download_url:`https://github.com/storytold/${id}/releases/download/${tag}/${name}`,size:100,digest:null}]
    };
    const etag=`"${id}-${generation}-${url.search}"`;
    if(route.request().headers()['if-none-match']===etag) return route.fulfill({status:304,headers:{etag,'access-control-expose-headers':'etag, link'}});
    if(latest && id==='artcraftx') return route.fulfill({status:404,contentType:'application/json',body:'{}'});
    let body=latest?record:[record];
    const headers={etag,'access-control-expose-headers':'etag, link'};
    if(!latest && url.searchParams.get('per_page')==='100') {
      if(url.searchParams.get('page')==='1') headers.link='<unused>; rel="next"';
      else body=[{...record,tag_name:'v0.1.0',html_url:`https://github.com/storytold/${id}/releases/tag/v0.1.0`,assets:[]}];
    }
    if(!latest && url.searchParams.get('per_page')==='30') body=[{...record,tag_name:'v9.0.0-rc.1',prerelease:true,html_url:`https://github.com/storytold/${id}/releases/tag/v9.0.0-rc.1`}];
    await route.fulfill({status:200,headers,contentType:'application/json',body:JSON.stringify(body)});
  });
  await context.route('https://github.com/**',route=>route.abort());
  const page=await context.newPage(), errors=[];
  page.on('pageerror',error=>errors.push(String(error)));
  return {context,page,hub:new HubPage(page),errors,requests,calls:()=>calls,newRelease:()=>generation++,limit:()=>limited=true};
}

(async()=>{
  await fs.mkdir(output,{recursive:true});
  const browser=await chromium.launch({headless:true,executablePath:process.env.CHROME_EXECUTABLE || undefined,args:['--use-angle=swiftshader','--enable-unsafe-swiftshader']});
  try {
    const desktop=await contextFor(browser,'en','dark');
    try {
      await desktop.hub.open();
      await desktop.hub.cached((c,count)=>Object.keys(c.apps).length===count && c.checked_at>0,ids.length);
      assert.equal(desktop.calls(),ids.length);
      assert((await desktop.hub.cache()).apps.figcraft.length>0);
      assert(desktop.requests.every(u=>u.pathname.endsWith('/releases/latest') && !u.search),'Startup must not load history/prereleases');
      await desktop.hub.screenshot('web-gray-en.png');
      desktop.newRelease();
      await desktop.hub.refresh();
      await desktop.hub.cached(c=>c.apps.photocraft[0].tag==='v0.5.1');
      assert.equal(desktop.calls(),ids.length*2);
      desktop.newRelease();
      await desktop.page.reload(); await desktop.hub.ready();
      await desktop.hub.cached(c=>c.apps.photocraft[0].tag==='v0.5.2');
      // A recent cache never suppresses the online startup check.
      assert.equal(desktop.calls(),ids.length*3);
      const previous=(await desktop.hub.cache()).checked_at;
      await desktop.page.evaluate(()=>window.craftTestClockOffset=3_601_000);
      await desktop.page.mouse.move(450,250);
      await desktop.hub.cached((c,previous)=>c.checked_at>previous+3500,previous);
      assert.equal(desktop.calls(),ids.length*4);
      const before=await desktop.hub.cache();
      desktop.limit(); await desktop.hub.refresh();
      await desktop.hub.cached((c,count)=>Object.keys(c.errors).length===count,ids.length);
      const after=await desktop.hub.cache();
      assert.deepEqual(after.apps,before.apps); assert.equal(after.checked_at,before.checked_at);
      assert.equal(desktop.calls(),ids.length*4+1,'Rate limit must stop further API requests');
      assert.deepEqual(desktop.errors,[]);
      await desktop.hub.screenshot('web-rate-limit-en.png');
      console.log(`PASS: WASM startup, all ${ids.length} apps including MaterialCraft and TextureCraft, manual refresh, fresh-cache reload, hourly refresh, quota failure/cache preservation`);
    } finally { await desktop.context.tracing.stop({path:path.join(output,'desktop-trace.zip')}); await desktop.context.close(); }
    const lazy=await contextFor(browser,'en','dark');
    try {
      await lazy.hub.open();
      await lazy.hub.cached((c,count)=>Object.keys(c.apps).length===count && c.checked_at>0,ids.length);
      const checked=(await lazy.hub.cache()).checked_at;
      await lazy.hub.screenshot('web-before-history.png');
      await lazy.page.waitForTimeout(250); // allow egui's async catalog layout to settle
      // PhotoCraft's View releases button, checked against the resulting app-specific requests.
      await lazy.hub.canvas.click({position:{x:385,y:480}});
      await lazy.page.waitForTimeout(500);
      await lazy.hub.screenshot('web-after-history-click.png');
      await lazy.hub.cached(c=>c.apps.photocraft.some(r=>r.tag==='v0.1.0'));
      assert.equal(lazy.calls(),ids.length+2);
      assert(lazy.requests.slice(ids.length).every(u=>u.pathname==='/repos/storytold/photocraft/releases' && u.searchParams.get('per_page')==='100'));
      assert.equal((await lazy.hub.cache()).checked_at,checked,'History must not change complete-check time');
      await lazy.page.reload(); await lazy.hub.ready();
      await lazy.hub.cached((c,count)=>Object.keys(c.apps).length===count && c.apps.photocraft.some(r=>r.tag==='v0.1.0'),ids.length);
      await lazy.page.waitForFunction(()=>JSON.parse(localStorage.getItem('craft-hub.web.catalog.v1')).pages['https://api.github.com/repos/storytold/photocraft/releases/latest']);
      // Reload sends latest requests only and preserves the older cached release.
      await lazy.hub.screenshot('web-lazy-history.png');
      assert(lazy.requests.slice(ids.length+2).every(u=>u.pathname.endsWith('/releases/latest')));
      assert.deepEqual(lazy.errors,[]);
      console.log('PASS: history loads only for selected app; reload/latest keeps cached history');
    } finally {await lazy.context.tracing.stop({path:path.join(output,'history-trace.zip')});await lazy.context.close();}
    const previews=await contextFor(browser,'en','dark');
    try {
      await previews.hub.open();
      await previews.hub.cached((c,count)=>Object.keys(c.apps).length===count && c.checked_at>0,ids.length);
      await previews.hub.screenshot('web-before-preview-toggle.png');
      await previews.hub.canvas.click({position:{x:358,y:39}});
      await previews.hub.cached(c=>c.apps.photocraft[0].tag==='v9.0.0-rc.1');
      assert.equal(previews.calls(),ids.length*2);
      assert(previews.requests.slice(ids.length).every(u=>u.searchParams.get('per_page')==='30' && u.searchParams.get('page')==='1'));
      await previews.hub.screenshot('web-prereleases.png');
      await previews.hub.canvas.click({position:{x:358,y:39}});
      await previews.page.waitForFunction(()=>JSON.parse(localStorage.getItem('craft-hub.web.preferences.v1')).prereleases===false);
      await previews.page.waitForTimeout(1000);
      assert.equal(previews.calls(),ids.length*3);
      assert(previews.requests.slice(ids.length*2).every(u=>u.pathname.endsWith('/releases/latest')));
      assert((await previews.hub.cache()).apps.photocraft.some(r=>r.tag==='v9.0.0-rc.1'),'Toggling does not discard cached history');
      assert.deepEqual(previews.errors,[]);
      console.log('PASS: prereleases are opt-in; toggling off restores stable-only checks without losing cache');
    } finally {await previews.context.tracing.stop({path:path.join(output,'preview-trace.zip')});await previews.context.close();}
    await Promise.all([
      ['ro','dark_green',{width:1340,height:890},'web-green-ro.png'],
      ['ro','dark',{width:390,height:844},'web-mobile-ro.png'],
    ].map(async([language,appearance,viewport,name])=>{
      const item=await contextFor(browser,language,appearance,viewport);
      try {
        await item.hub.open(); await item.hub.cached((c,count)=>Object.keys(c.apps).length===count && c.checked_at>0,ids.length);
        assert.deepEqual(item.errors,[]); await item.hub.screenshot(name);
        console.log(`PASS: ${language}/${appearance}, ${viewport.width}px viewport`);
      } finally {await item.context.tracing.stop({path:path.join(output,`${name}.trace.zip`)});await item.context.close();}
    }));
  } finally { await browser.close(); }
})().catch(error=>{console.error(error);process.exitCode=1;});
