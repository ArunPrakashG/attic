// Bars, sliders and the cost chart.
const $ = (id) => document.getElementById(id), still = matchMedia('(prefers-reduced-motion:reduce)').matches;
const css = getComputedStyle(document.documentElement), C = { deep: '#0b3c43', amber: '#ffb81f', ink: '#0a2529', line: '#c9d6d5', disk: '#9db0b1' };
const canvas = (el) => { const r = Math.min(devicePixelRatio || 1, 2), w = el.clientWidth, h = el.clientHeight; el.width = w * r; el.height = h * r; const g = el.getContext('2d'); g.scale(r, r); return [g, w, h]; };

// Measured seconds: uncached, cached, hard disk
const bar = (who, s, max, c) => `<div class="bar"><span>${who}</span><u style="--w:${(s / max).toFixed(4)};--c:${c}">${s} s</u></div>`;
$('bigbars').innerHTML = bar('Attic, uncached', 26.5, 26.5, C.deep) + bar('Hard disk', 4.1, 26.5, C.disk) + bar('Attic, cached', 0.4, 26.5, C.amber);
$('jobs').innerHTML = [['10,000 small files, many at once', 1.8, 0.5, 8], ['1,000 small files, one by one', 1.5, 1, 1.4], ['Ten jumps inside a 512 MB file', 1, 0.02, 0.14], ['Listing every folder of 10,000 files', 0.23, 0.26, 0.11]]
  .map(([job, a, b, d]) => { const m = Math.max(a, b, d); return `<div><strong>${job}</strong>${[['Attic, uncached', a, C.deep], ['Attic, cached', b, C.amber], ['Hard disk', d, C.disk]].map(([n, s, c]) => bar('', s, m, c).replace('<span></span>', '').replace('<u ', '<u aria-label="' + n + ', ' + s + ' seconds" ')).join('')}</div>`; }).join('');
$('rivals').innerHTML = [['Attic', 1.5], ['ZeroFS', 2.5], ['JuiceFS', 95], ['geesefs', 98], ['rclone', 106]].map(([n, s], i) => bar(n, s, 106, i ? C.disk : C.deep)).join('');

// How much of the SSD Attic may use
const SIZES = [5, 10, 20, 50, 100, 200, 500], track = (el) => el.style.setProperty('--at', 100 * (el.value - el.min) / (el.max - el.min) + '%');
function cache() {
  const gb = SIZES[+$('size').value], n = gb * 2; track($('size')); $('sizeOut').textContent = gb + ' GB'; $('size').setAttribute('aria-valuetext', gb + ' GB');
  $('fits').textContent = 'Room for about ' + n.toLocaleString('en') + ' files of 512 MB that open in 0.4 seconds, not 26.5.';
  const [g, w, h] = canvas($('stack')); let s = 22; while (Math.floor(w / s) * Math.floor(h / s) < 1000) s -= .5; const cols = Math.floor(w / s);
  for (let i = 0; i < 1000; i++) { const x = (i % cols) * s, y = Math.floor(i / cols) * s; g.fillStyle = i < n ? C.amber : '#d5e0df'; g.fillRect(x, y, s - 2, s - 2); }
}
$('size').oninput = cache;

// Cost
const amount = (v) => { const g = 10 * Math.pow(400, v / 100); return g < 100 ? Math.round(g / 5) * 5 : g < 1000 ? Math.round(g / 10) * 10 : Math.round(g / 100) * 100; };
function cost() {
  const gb = amount(+$('gb').value), usd = Math.round(Math.max(0, gb - 10) * 1.85) / 100, drive = +$('drive').value || 0, m = usd ? drive / usd : Infinity;
  track($('gb')); $('gbOut').textContent = gb >= 1000 ? (gb / 1000).toFixed(1).replace('.0', '') + ' TB' : gb + ' GB'; $('gb').setAttribute('aria-valuetext', $('gbOut').textContent);
  $('usd').textContent = usd ? '$' + usd.toFixed(2) : 'Free'; $('price').lastElementChild.textContent = usd ? 'a month' : 'at this size';
  const time = m >= 24 ? (m / 12).toFixed(m > 120 ? 0 : 1).replace('.0', '') + ' years' : Math.max(1, Math.round(m)) + (Math.round(m) <= 1 ? ' month' : ' months');
  $('verdict').textContent = !drive ? '' : m === Infinity ? 'This much is free.' : m < 12 ? 'You’d have paid for the drive after ' + time + '. For this much, buy the drive.' : 'It takes ' + time + ' to spend what the drive costs today.';
  const el = $('chart'), W = el.clientWidth, H = el.clientHeight, L = 52, R = 14, T = 34, B = 34, top = Math.max(drive * 1.35, Math.min(usd * 36, drive * 2.2)) || 100;
  const x = (k) => L + (W - L - R) * k / 36, y = (v) => H - B - (H - T - B) * v / top, step = [10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 5000].find((s) => top / s <= 5) || 10000;
  let s = ''; for (let v = 0; v <= top; v += step) s += `<path d="M${L} ${y(v)}H${W - R}" stroke="${C.line}"/><text x="${L - 10}" y="${y(v) + 5}" text-anchor="end" fill="#3f5a5d">$${v}</text>`;
  for (const [k, n] of [[0, 'Today'], [12, '1 year'], [24, '2 years'], [36, '3 years']]) s += `<text x="${x(k)}" y="${H - 8}" text-anchor="${k === 36 ? 'end' : k ? 'middle' : 'start'}" fill="#3f5a5d">${n}</text>`;
  const end = usd ? Math.min(36, top / usd) : 36, ly = y(usd * end);
  s += `<path d="M${x(0)} ${y(0)}L${x(end)} ${ly}V${y(0)}Z" fill="${C.amber}" opacity=".28"/><path d="M${x(0)} ${y(0)}L${x(end)} ${ly}" stroke="${C.ink}" stroke-width="3" fill="none"/>`;
  if (drive) s += `<path d="M${L} ${y(drive)}H${W - R}" stroke="${C.ink}" stroke-width="2" stroke-dasharray="3 6"/><text x="${L + 4}" y="${y(drive) - 10}" fill="${C.ink}" font-weight="600">New drive, $${drive}</text>`;
  if (m < 36) s += `<circle cx="${x(m)}" cy="${y(drive)}" r="6" fill="${C.amber}" stroke="${C.ink}" stroke-width="2.5"/>`;
  if (usd) s += `<text x="${x(end * .55) - 12}" y="${y(usd * end * .55) - 10}" text-anchor="end" fill="${C.ink}" font-weight="600">Attic, $${Math.round(usd * 36).toLocaleString('en')} in 3 years</text>`;
  el.innerHTML = s;
}
$('gb').oninput = $('drive').oninput = cost;

const all = () => { cache(); cost(); }; let wide = innerWidth; all(); addEventListener('resize', () => { if (innerWidth !== wide) { wide = innerWidth; all(); } });
