// Four small pictures above the feature lists. Each is drawn as a function of t (0 to 1), looping.
(() => {
  const col = {}, colours = () => ['ink', 'mute', 'line', 'cl', 'cls', 'pc', 'pcs', 'card', 'band', 'bg', 'hd'].forEach((n) => { col[n] = css(n); });
  const font = (g, w, s) => { g.font = w + ' ' + s + 'px "Instrument Sans",sans-serif'; }, box = (g, x, y, w, h, r, f) => { g.beginPath(); g.roundRect(x, y, w, h, r); if (f) { g.fillStyle = f; g.fill(); } };
  const say = (g, t, x, y, c = 'mute', w = 500, s = 14.5) => { font(g, w, s); g.fillStyle = col[c]; g.fillText(t, x, y); }, step = (t, a, b) => ease((t - a) / (b - a));
  const pics = {
    // a video as pieces: the start, then a jump
    fo(g, W, H, t) { const n = 36, x0 = 28, w = W - 56, cw = w / n, y = H / 2 - 24, head = t < .42 ? mix(0, 6, clamp(t / .42)) : mix(23, 29, clamp((t - .46) / .46));
      say(g, 'Video, 4.2 GB', x0, y - 26, 'ink', 600, 16); let got = 0;
      for (let i = 0; i < n; i++) { const a = i < 9 ? i / 9 * .3 : i >= 23 && i < 32 ? .46 + (i - 23) / 9 * .32 : 9, on = clamp((t - a) / .05), kept = clamp((t - a - .07) / .05); if (on >= 1) got++; box(g, x0 + i * cw, y, cw - 3, 48, 3, col.card); g.strokeStyle = col.line; g.lineWidth = 1; g.stroke(); if (on) { g.globalAlpha = on; box(g, x0 + i * cw, y, cw - 3, 48, 3, kept > .5 ? col.pc : col.cl); g.globalAlpha = 1; } }
      const hx = x0 + head * cw + 2; box(g, hx - 2, y - 9, 4, 66, 2, col.ink); say(g, got ? 'Downloaded: only the ' + (t < .46 ? 'start' : 'two parts you watched') : 'Nothing downloaded yet', x0, y + 78); },
    // small files flow into a block, the block goes up
    fs(g, W, H, t) { const bx = W * .5, by = H / 2 - 44, up = step(t, .66, .84), wdt = [26, 18, 34, 22, 30, 16, 28, 20, 24, 32, 18, 26]; const bX = mix(bx - 60, W - 154, up);
      say(g, 'Small files', 28, 34); g.textAlign = 'center'; if (up < .05) say(g, 'One 1 MB block', bx, 34); g.textAlign = 'right'; say(g, 'Your storage', W - 28, 34); g.textAlign = 'left';
      box(g, W - 160, by - 6, 132, 100, 10); g.setLineDash([4, 5]); g.strokeStyle = col.hd; g.lineWidth = 1.4; g.stroke(); g.setLineDash([]); box(g, bX, by, 120, 88, 8, col.card); g.strokeStyle = up ? col.cl : col.line; g.lineWidth = 1.5; g.stroke();
      const slot = [[0, 0], [1, 0], [2, 0], [3, 0], [0, 1], [1, 1], [2, 1], [3, 1], [0, 2], [1, 2], [2, 2], [3, 2]]; wdt.forEach((w, i) => { const p = step(t, .05 + i * .035, .22 + i * .035), sx = 28 + (i % 4) * Math.min(40, W * .075), sy = by + 2 + (i >> 2) * 30, dx = bX + 8 + slot[i][0] * 26.5, dy = by + 8 + slot[i][1] * 25; box(g, mix(sx, dx, p), mix(sy, dy, p) - Math.sin(p * Math.PI) * 14, mix(w * .8, 24, p), 22, 4, up ? (up < 1 ? col.cl : col.pc) : i % 3 ? col.pc : col.hd); });
      say(g, up >= 1 ? 'Uploaded once, not twelve times' : up ? 'Uploading' : 'Packing', 28, H - 24, up ? 'ink' : 'mute'); },
    // the cache: a fixed limit, the oldest leaves
    fc(g, W, H, t) { const x0 = 28, w = W - 56, y = H / 2 - 22, items = [['Old video', .3], ['Photos', .22], ['Project', .3]], inn = step(t, .3, .62), sh = .3 * inn; say(g, 'Cache on your SSD', x0, 34, 'ink', 600, 16); g.textAlign = 'right'; say(g, 'Your limit', W - 28, 34); g.textAlign = 'left';
      g.save(); box(g, x0, y, w, 52, 8, col.card); g.clip(); let x = x0 - sh * w; [...items, ['New video', .3]].forEach(([n, s], i) => { const ww = s * w; g.globalAlpha = i ? 1 : 1 - inn; box(g, x + 1.5, y + 3, ww - 3, 46, 6, i === 3 && inn < 1 ? col.cl : col.pc); g.fillStyle = col.card; font(g, 600, W < 420 ? 13 : 15); g.textBaseline = 'middle'; if (i < 3 || inn > .3) g.fillText(n, x + 13, y + 27); g.textBaseline = 'alphabetic'; g.globalAlpha = 1; x += ww; }); g.restore();
      box(g, x0, y, w, 52, 8); g.strokeStyle = col.hd; g.lineWidth = 1.4; g.stroke(); g.beginPath(); g.moveTo(W - 28, 42); g.lineTo(W - 28, y); g.stroke();
      say(g, t < .3 ? 'Nearly full' : inn < 1 ? 'You open a new video' : 'The old video is still in your storage', x0, y + 82, inn < 1 ? 'mute' : 'ink'); },
    // what the file manager shows
    fe(g, W, H, t) { const w = Math.min(330, W - 56), x = (W - w) / 2, y = 28, h = H - 56, st = t < .34 ? 0 : t < .68 ? 1 : 2; box(g, x, y, w, h, 12, col.card); g.strokeStyle = col.line; g.lineWidth = 1; g.stroke();
      box(g, x + 18, y + 20, 26, 11, 3, col.ink); box(g, x + 18, y + 35, 26, 11, 3); g.strokeStyle = col.ink; g.setLineDash([3, 2.4]); g.lineWidth = 1.5; g.stroke(); g.setLineDash([]); say(g, 'Attic', x + 58, y + 32, 'ink', 600, 17); say(g, '544 GB used, $9.88 a month', x + 58, y + 52);
      g.strokeStyle = col.line; g.beginPath(); g.moveTo(x, y + 74); g.lineTo(x + w, y + 74); g.stroke(); const cy = y + 74 + (h - 74) / 2, p = clamp((t - .34) / .34);
      if (st === 0) { g.beginPath(); g.arc(x + 31, cy, 7, 0, 7); g.strokeStyle = col.hd; g.lineWidth = 2.5; g.stroke(); say(g, 'Offline, 3 changes waiting', x + 58, cy + 5, 'ink'); }
      if (st === 1) { g.lineWidth = 3; g.strokeStyle = col.line; g.beginPath(); g.arc(x + 31, cy, 9, 0, 7); g.stroke(); g.strokeStyle = col.cl; g.beginPath(); g.arc(x + 31, cy, 9, -1.57, -1.57 + p * 6.28); g.stroke(); say(g, 'Sending ' + (3 - Math.floor(p * 3) || 1) + (3 - Math.floor(p * 3) > 1 ? ' changes' : ' change'), x + 58, cy + 5, 'ink'); }
      if (st === 2) { g.beginPath(); g.arc(x + 31, cy, 10, 0, 7); g.fillStyle = col.pc; g.fill(); g.strokeStyle = col.card; g.lineWidth = 2.2; g.beginPath(); g.moveTo(x + 26.5, cy + .5); g.lineTo(x + 30, cy + 4); g.lineTo(x + 36, cy - 3.5); g.stroke(); say(g, 'Everything is sent', x + 58, cy + 5, 'ink'); } } };
  const all = Object.keys(pics).map((id) => { const o = { c: $('#' + id), on: false, t: .9 }; o.draw = () => { const [g, W, H] = fit(o.c); g.clearRect(0, 0, W, H); g.lineCap = 'butt'; g.textAlign = 'left'; g.textBaseline = 'alphabetic'; pics[id](g, W, H, o.t); }; return o; });
  let from = 0; const tick = (n) => { const live = all.filter((o) => o.on); if (!live.length) { from = 0; return; } if (!from) from = n; live.forEach((o) => { o.at = o.at || n; o.t = Math.min(1, ((n - o.at) / 1000 % 9) / 7.4); o.draw(); }); requestAnimationFrame(tick); };
  colours(); all.forEach((o) => { o.draw(); new ResizeObserver(o.draw).observe(o.c); if (!still) seen(o.c, (v) => { const idle = !all.some((q) => q.on); o.on = v; o.at = 0; if (v && idle) requestAnimationFrame(tick); }, .5); }); onTheme.push(() => { colours(); all.forEach((o) => o.draw()); }); document.fonts.ready.then(() => all.forEach((o) => o.draw()));
  window.__feats = (t) => all.forEach((o) => { o.on = false; o.t = t; o.draw(); });
})();
