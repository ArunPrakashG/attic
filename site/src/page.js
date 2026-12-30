// Theme, the race at real speed, sliders and the cost chart.
const $ = (s) => document.querySelector(s), still = matchMedia('(prefers-reduced-motion:reduce)').matches, clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v)), mix = (a, b, t) => a + (b - a) * t, ease = (t) => (t = clamp(t), t < .5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);
const root = document.documentElement, css = (n) => getComputedStyle(root).getPropertyValue('--' + n).trim(), onTheme = [];
const setTheme = (d) => { root.dataset.theme = d ? 'dark' : 'light'; $('#theme').textContent = d ? 'Light theme' : 'Dark theme'; onTheme.forEach((f) => f()); };
setTheme(root.dataset.theme === 'dark'); $('#theme').onclick = () => setTheme(root.dataset.theme !== 'dark');
const fit = (c) => { const d = Math.min(devicePixelRatio || 1, 2), w = c.clientWidth, h = c.clientHeight; if (c.width !== Math.round(w * d) || c.height !== Math.round(h * d)) { c.width = Math.round(w * d); c.height = Math.round(h * d); } const g = c.getContext('2d'); g.setTransform(d, 0, 0, d, 0, 0); return [g, w, h]; };
const seen = (el, f, th = .35) => new IntersectionObserver((e) => f(e[e.length - 1].isIntersecting), { threshold: th }).observe(el);

// A race: button, sentence, note, lanes of [name, seconds, colour]. All bars grow at the same pace, so length is time.
const RACES = [
  ['Many small files', 'Read 10,000 small files, 32 at once', 'One download brings many small files, so Attic is ahead of the disk with nothing cached.', [['Attic, cached', .5, 'pc'], ['Attic, uncached', 1.8, 'cl'], ['Hard disk', 8, 'hd']]],
  ['Import photos', 'Copy 600 photos (2.5 GB) onto the drive', 'They’re saved on your SSD. The upload follows in the background, and took about two minutes.', [['Attic', 4.4, 'pc'], ['Hard disk', 23.2, 'hd']]],
  ['One large file', 'Read a whole 512 MB file', 'Uncached, the disk wins clearly. The whole file has to come over the internet, here a 158 Mbps line. A video starts long before that.', [['Attic, cached', .4, 'pc'], ['Hard disk', 4.1, 'hd'], ['Attic, uncached', 26.5, 'cl']]]];
let runs = [], raceId = 0, raced = false;
const raceAt = (t) => runs.forEach((r) => { const v = Math.min(t, r.s); r.bar.style.width = v / r.top * 100 + '%'; r.out.textContent = v.toFixed(1) + ' s'; });
const race = () => { const id = ++raceId, a = performance.now(), end = runs[0].top; if (still) return raceAt(end); const f = (n) => { if (id !== raceId) return; const t = (n - a) / 1000; raceAt(Math.max(0, t)); if (t < end) requestAnimationFrame(f); }; requestAnimationFrame(f); };
const lanes = (k) => { const [, t, n, rows] = RACES[k], top = Math.max(...rows.map((r) => r[1])); [...$('#races').children].forEach((b, i) => b.setAttribute('aria-pressed', i === k)); $('#racet').textContent = t; $('#racen').textContent = n;
  $('#lanes').innerHTML = rows.map(([a, , c]) => `<div data-c="${c}"><b>${a}</b><div><i></i></div><output aria-live="off"></output></div>`).join(''); runs = [...document.querySelectorAll('#lanes>div')].map((d, i) => ({ s: rows[i][1], top, bar: d.querySelector('i'), out: d.querySelector('output') })); };
RACES.forEach(([n], i) => { const b = document.createElement('button'); b.type = 'button'; b.textContent = n; b.onclick = () => { raced = true; lanes(i); race(); }; $('#races').append(b); });
lanes(0); raceAt(99); seen($('#race'), (v) => { if (v && !raced) { raced = true; race(); } }, .6); $('#again').onclick = race;

const sizes = [5, 10, 20, 50, 100, 200, 500], size = $('#size'), gb = $('#gb'), drive = $('#drive'), money = (v) => '$' + v.toFixed(v < 100 ? 2 : 0);
const cache = () => { const v = sizes[size.value]; size.style.setProperty('--p', size.value / 6 * 100 + '%'); $('#sizeo').textContent = v + ' GB'; $('#fits').textContent = 'Room for about ' + (v * 2).toLocaleString('en') + ' files of 512 MB. Each reads in 0.4 seconds, not 26.5.'; }; size.oninput = cache; cache();
// Side by side with other tools. A job: button, sentence, unit, note, rows of [tool, value, own text].
const JOBS = [
  ['Many small files', 'Read 1,000 small files, one after another', 's', 'Attic and ZeroFS keep small files packed together. The others ask for each file separately.', [['Attic', 1.5], ['ZeroFS', 2.5], ['JuiceFS', 95], ['geesefs', 98], ['rclone', 106]]],
  ['Jump in a video', 'Ten jumps to different places in a 512 MB file', 's', 'Each jump needs only a small part of the file.', [['Attic', .99], ['ZeroFS', 2.2], ['JuiceFS', 3.1], ['geesefs', 2.9], ['rclone', 15]]],
  ['One large file', 'Read a whole 512 MB file', 's', 'All five are held back by the internet line here, so there’s little between them.', [['Attic', 26.5], ['ZeroFS', 29.1], ['JuiceFS', 27.6], ['geesefs', 27.5], ['rclone', 30.9]]],
  ['List folders', 'List every folder of a drive with 10,000 files', 's', 'Attic keeps the whole list on your PC. The test stopped geesefs after 300 seconds.', [['Attic', .23], ['ZeroFS', 1.07], ['JuiceFS', 1.02], ['geesefs', 300, 'over 300 s'], ['rclone', 142]]],
  ['Unpack an archive', 'Unpack 10,000 files onto the drive', 's', 'JuiceFS was set to upload later here. With its default setting it took over 300 seconds. rclone wasn’t part of this test.', [['SSD itself', .88], ['Attic', 1.6], ['geesefs', 4], ['ZeroFS', 9.4], ['JuiceFS', 13.1]]],
  ['Build a program', 'Compile a small Rust project on the drive', 's', 'ZeroFS took 39.4 seconds in one round and 13.8 in the other. geesefs can’t run programs. A build much larger than the cache is slower, see the roadmap.', [['SSD itself', 12.9], ['Attic', 13.2], ['JuiceFS', 15.8], ['ZeroFS', 26.6, '13.8 to 39.4 s']]],
  ['Memory', 'Memory in use after reading a 512 MB file', 'MB', 'ZeroFS and geesefs keep file contents in memory. Attic leaves that to the system.', [['Attic', 7], ['rclone', 113], ['JuiceFS', 180], ['ZeroFS', 498], ['geesefs', 528]]]];
const job = (k) => { const [, t, u, n, rows] = JOBS[k], top = Math.max(...rows.map((r) => r[1])); [...$('#jobs').children].forEach((b, i) => b.setAttribute('aria-pressed', i === k)); $('#jobt').textContent = t + (u === 's' ? ', in seconds' : ''); $('#jobn').textContent = n;
  $('#rivals').innerHTML = rows.map(([a, v, x]) => `<div class="${a === 'Attic' ? 'me' : ''}"><span>${a}</span><span><i style="width:0"></i>${x || v + ' ' + u}</span></div>`).join(''); const bars = [...document.querySelectorAll('#rivals i')], go = () => bars.forEach((b, i) => { b.style.width = `calc((100% - 118px) * ${rows[i][1] / top})`; }); still ? go() : requestAnimationFrame(() => requestAnimationFrame(go)); };
JOBS.forEach(([n], i) => { const b = document.createElement('button'); b.type = 'button'; b.textContent = n; b.onclick = () => job(i); $('#jobs').append(b); }); job(0);
const cost = () => {
  const g = Math.round(20 * Math.pow(100, gb.value / 100) / 10) * 10, usd = Math.max(0, g - 10) * .0185, d = clamp(+drive.value || 1, 1, 9999), m = d / usd, y = m / 12;
  gb.style.setProperty('--p', gb.value + '%'); $('#gbo').textContent = g >= 1000 ? (g / 1000).toFixed(1).replace('.0', '') + ' TB' : g + ' GB'; $('#usd').textContent = money(usd);
  $('#verdict').textContent = 'After ' + (y >= 1.05 ? y.toFixed(1) + ' years' : Math.max(1, Math.round(m)) + ' months') + ' you’ve paid as much as the drive costs today.';
  const top = Math.max(d, usd * 36) * 1.18, X = (v) => 56 + v / 36 * 520, Y = (v) => 280 - v / top * 250, ln = css('line'), mu = css('mute'), ink = css('ink'), c = css('cl'); let s = '';
  [0, 12, 24, 36].forEach((v) => { s += `<line x1="${X(v)}" x2="${X(v)}" y1="30" y2="280" stroke="${ln}"/><text x="${X(v)}" y="306" fill="${mu}" text-anchor="${v === 36 ? 'end' : v ? 'middle' : 'start'}">${v ? v / 12 + (v === 12 ? ' year' : ' years') : 'Today'}</text>`; });
  const low = usd * 18 > d * .8 && usd * 18 < d * 1.25;
  s += `<path d="M${X(0)} 280L${X(36)} ${Y(usd * 36)}V280z" fill="${c}" opacity=".12"/><path d="M${X(0)} 280L${X(36)} ${Y(usd * 36)}" stroke="${c}" stroke-width="3" fill="none"/><path d="M${X(0)} ${Y(d)}H${X(36)}" stroke="${ink}" stroke-width="2" stroke-dasharray="2 6" stroke-linecap="round"/><text x="${X(0) + 6}" y="${Y(d) - 10}" fill="${ink}">New drive, $${d}</text><text x="${X(36) - 6}" y="${Math.min(270, Y(usd * 36) + (usd * 36 > d ? -12 : 26))}" text-anchor="end" fill="${c}">Attic, $${Math.round(usd * 36).toLocaleString('en')} in 3 years</text>`;
  if (m < 36) s += `<circle cx="${X(m)}" cy="${Y(d)}" r="7" fill="${css('band')}" stroke="${ink}" stroke-width="2.500"/>`; $('#chart').innerHTML = s; };
gb.oninput = drive.oninput = cost; cost(); onTheme.push(cost);
