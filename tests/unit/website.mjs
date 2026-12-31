// Offline checks for the GitHub Pages project path. Run with node tests/unit/website.mjs.
import assert from 'node:assert/strict';
import {readFileSync, statSync} from 'node:fs';

const site = new URL('../../website/', import.meta.url);
const owner = 'rgsix';
const base = new URL(`https://${owner}.github.io/pane-ferry/`);
const repository = `https://github.com/${owner}/pane-ferry`;
const read = path => readFileSync(new URL(path, site), 'utf8');
const routes = ['', 'guide/', 'faq/', 'download/'];
const urls = routes.map(route => new URL(route, base).href);
const sitemap = Array.from(read('sitemap.xml').matchAll(/<loc>([^<]+)<\/loc>/g), m => m[1]);
assert.deepEqual(sitemap.sort(), [...urls].sort());
assert.ok(read('robots.txt').includes('Sitemap: ' + base + 'sitemap.xml'));
const summary = read('llms.txt');
const titles = new Set();
const descriptions = new Set();
const homepage = read('index.html');

// Links on a previous Pages domain would otherwise pass as external links.
function checkProjectLinks(text) {
  for (const [root] of text.matchAll(/https?:\/\/(?:[\w-]+\.github\.io|github\.com\/[\w-]+)\/pane-ferry\b/gi)) {
    assert.ok(root + '/' === base.href || root === repository, root);
  }
}
const readme = read('../README.md');
assert.ok(readme.includes(`[官网](${base.href})`));
for (const text of [readme, summary, read('robots.txt')]) checkProjectLinks(text);

// Resolve URLs against the deployed path so absolute links escaping the repository fail.
function checkLink(value, page) {
  const target = new URL(value, page);
  assert.equal(target.protocol, 'https:', value);
  if (target.origin !== base.origin) return;
  assert.ok(target.href.startsWith(base.href), page + ' -> ' + value);
  const path = target.pathname.slice(base.pathname.length);
  const file = path + (target.pathname.endsWith('/') ? 'index.html' : '');
  assert.ok(statSync(new URL(file, site)).isFile(), file);
  if (target.hash) assert.ok(read(file).includes('id="' + target.hash.slice(1) + '"'), value);
}

for (const route of [...routes, '404.html']) {
  const url = new URL(route, base).href;
  const html = read(route + (route.endsWith('.html') ? '' : 'index.html'));
  checkProjectLinks(html);
  for (const [, value] of html.matchAll(/\s(?:href|src)="([^"]+)"/g)) checkLink(value, url);
  assert.equal(html.match(/<h1\b/g)?.length, 1, url);
  if (route === '404.html') {
    assert.match(html, /name="robots" content="noindex"/);
    continue;
  }
  assert.doesNotMatch(html, /noindex/);
  assert.ok(html.includes('<link rel="canonical" href="' + url + '">'), url);
  assert.ok(html.includes('property="og:url" content="' + url + '"'), url);
  checkLink(html.match(/property="og:image" content="([^"]+)"/)[1], url);
  assert.ok(summary.includes('(' + url + ')'), url);
  assert.ok(homepage.includes('<a href="./' + route + '"'), route);
  titles.add(html.match(/<title>([^<]+)<\/title>/)[1]);
  descriptions.add(html.match(/name="description" content="([^"]+)"/)[1]);

  const data = JSON.parse(html.match(/<script type="application\/ld\+json">([\s\S]*?)<\/script>/)[1]);
  assert.equal(data['@context'], 'https://schema.org');
  const entity = type => data['@graph'].find(item => item['@type'] === type);
  if (route) {
    const crumbs = entity('BreadcrumbList').itemListElement;
    assert.deepEqual(crumbs.map(item => item.item), [base.href, url]);
    assert.deepEqual(crumbs.map(item => item.position), [1, 2]);
    assert.ok(html.includes('aria-current="page">' + crumbs[1].name + '</span>'));
  } else {
    assert.equal(entity('WebSite').url, url);
    const app = entity('SoftwareApplication');
    assert.equal(app.downloadUrl, base.href + 'download/');
    const tag = 'v' + app.softwareVersion;
    assert.ok(html.includes('>' + tag + '<') && summary.includes(tag));
    const downloads = read('download/index.html');
    const packages = [...downloads.matchAll(/href="https:\/\/github\.com\/[\w-]+\/pane-ferry\/releases\/download\/([^/]+)\/([^"]+)"/g)];
    assert.equal(packages.length, 6);
    for (const [, version, name] of packages) {
      assert.equal(version, tag);
      assert.ok(name === 'SHA256SUMS' || name.includes(app.softwareVersion), name);
    }
    const filenames = packages.map(([, , name]) => name).filter(name => name !== 'SHA256SUMS');
    const checksums = [...downloads.matchAll(/<code>(paneferry[^<]+)<\/code>\s*<code>([a-f\d]{64})<\/code>/g)];
    assert.equal(new Set(filenames).size, 5);
    assert.deepEqual(checksums.map(([, name]) => name).sort(), filenames.sort());
    assert.equal(new Set(checksums.map(([, , hash]) => hash)).size, 5);
  }
}

assert.equal(titles.size, routes.length);
assert.equal(descriptions.size, routes.length);
console.log('Verified 4 canonical pages, 404, internal links, JSON-LD, release references and sitemap.');
