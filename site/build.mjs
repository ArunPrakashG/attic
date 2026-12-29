// Builds site/dist: joins the scripts, puts a content hash in asset names, writes the Markdown copy of the page.
import { readFileSync as rd, writeFileSync as wr, rmSync, mkdirSync, cpSync } from 'node:fs';
import { createHash } from 'node:crypto';
process.chdir(new URL('.', import.meta.url).pathname);
const src = (f) => rd('src/' + f, 'utf8'), sha = (s, e = 'hex') => createHash('sha256').update(s).digest(e);
rmSync('dist', { recursive: true, force: true }); cpSync('public', 'dist', { recursive: true, filter: (f) => !f.endsWith('_headers') }); mkdirSync('dist/a');
const put = (name, ext, body) => { const p = `/a/${name}.${sha(body).slice(0, 10)}.${ext}`; wr('dist' + p, body); return p; };
const font = put('instrument-sans', 'woff2', rd('public/instrument-sans.woff2')); rmSync('dist/instrument-sans.woff2');
const css = put('site', 'css', src('site.css').replaceAll('/instrument-sans.woff2', font));
const js = put('app', 'js', ['page', 'desk', 'trace', 'feats'].map((f) => src(f + '.js')).join('\n'));
let html = src('index.html'); for (const [a, b] of [['/instrument-sans.woff2', font], ['/site.css', css], ['/app.js', js]]) { if (!html.includes('"' + a + '"')) throw new Error('not in the page: ' + a); html = html.replaceAll('"' + a + '"', '"' + b + '"'); }
wr('dist/index.html', html);
const inline = html.match(/<script>([^<]*)<\/script>/)[1]; wr('dist/_headers', rd('public/_headers', 'utf8').replace("'INLINE'", "'sha256-" + sha(inline, 'base64') + "'"));
const text = (s) => s.replace(/<b>(.*?)<\/b>/g, (_, b) => '**' + b.replace(/[.:]?$/, '.') + '** ').replace(/<a [^>]*href="(http[^"]*)"[^>]*>(.*?)<\/a>/g, '[$2]($1)').replace(/<[^>]*>/g, ' ').replace(/&amp;/g, '&').replace(/\s+/g, ' ').trim();
let body = html.slice(html.indexOf('<main'), html.indexOf('</footer>')).replace(/<div class="desk"[\s\S]*?(?=<div class="beats")/, '').replace(/<svg[\s\S]*?<\/svg>|<canvas[\s\S]*?<\/canvas>/g, '').replace(/<p class="acts">.*?<\/p>/, '').replace(/<div class="under">[\s\S]*?<\/div>/, '').replace(/<div class="two calc">[\s\S]*?(?=<p class="note">Cloudflare)/, '').replace(/<button type="button" id="again".*?<\/button>/, '').replace(/<div><label for="size">[\s\S]*?<\/div>/, '');
const out = [], re = /<table[\s\S]*?<\/table>|<(h1|h2|h3|li|p|dt|dd|button)\b[^>]*>([\s\S]*?)<\/\1>|<div data-s[\s\S]*?<\/output><\/div>|<div(?: class="me")?><span>[^<]*<\/span><span>[^<]*<\/span><\/div>/g;
body = body.replace(/<li( class="\w*")?><h3>/g, '<h3>'); // the roadmap nests lists
for (const m of body.matchAll(re)) {
  if (m[0].startsWith('<table')) { const rows = [...m[0].matchAll(/<tr[^>]*>([\s\S]*?)<\/tr>/g)].map((r) => [...r[1].matchAll(/<t[hd][^>]*>([\s\S]*?)<\/t[hd]>/g)].map((c) => text(c[1]))); out.push('### ' + text(m[0].match(/<caption>(.*?)<\/caption>/)[1]), rows.map((r, i) => '| ' + r.join(' | ') + ' |' + (i ? '' : '\n|' + ' --- |'.repeat(r.length))).join('\n')); continue; }
  const [, tag, inner] = m; if (!tag) { const [a, b] = m[0].startsWith('<div data-s') ? [m[0].match(/<b>(.*?)<\/b>/)[1], m[0].match(/<output>(.*?)<\/output>/)[1]] : [...m[0].matchAll(/<span>(.*?)<\/span>/g)].map((x) => x[1]); out.push('- ' + a + ': ' + b); continue; }
  const s = text(inner); if (!s) continue; out.push({ h1: '# ', h2: '## ', h3: '### ', li: '- ', button: '- ', dt: '### ', p: '', dd: '' }[tag] + s);
}
const md = out.join('\n\n').replace(/(\n- [^\n]*)\n(?=\n- )/g, '$1') + '\n'; wr('dist/index.md', md);
if (/undefined|<\w/.test(md)) throw new Error('markdown copy is broken');
wr('dist/llms.txt', '# Attic\n\n> ' + html.match(/name="description" content="([^"]*)"/)[1] + ' It is experimental, works on Linux today, and is not a backup. The code is at https://github.com/ArunPrakashG/attic.\n\n## Pages\n\n- [The whole page as Markdown](https://attic.arunprakashg.com/index.md): how it works, measured speed, comparison with other tools, features, cost, roadmap and limits\n\n## Maker\n\n- [Arun Prakash](https://arunprakashg.com/)\n');
console.log('built', css, js);
