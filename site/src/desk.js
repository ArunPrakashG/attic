// The desktop at the top: one 16 second film, worked out from its clock.
(() => {
  const desk = $('#desk'), wall = $('#wall'), vid = $('#video'), player = $('#player'), cur = $('#cur'), row = $('#target'), track = $('#track'), [u1, u2] = track.querySelectorAll('u'), head = track.querySelector('em'), beats = [...$('#beats').children], END = 16, cuts = [0, 6.5, 10.6, END];
  const ridge = (g, w, h, cols, t, n, base) => { for (let k = 0; k < n; k++) { const p = k / (n - 1), y0 = h * (base + (1 - base) * p * .82), amp = h * (.13 - p * .05); g.fillStyle = cols[k]; g.beginPath(); g.moveTo(0, h); for (let x = 0; x <= w + 6; x += 6) { const q = (x + t * (6 + k * 16)) / h + k * 7.3; g.lineTo(x, y0 - amp * (Math.sin(q * 1.7) * .55 + Math.sin(q * 3.9 + k) * .28 + Math.sin(q * 9.1 + k * 2) * .09)); } g.lineTo(w, h); g.fill(); } };
  const sky = (g, w, h, a, b) => { const s = g.createLinearGradient(0, 0, 0, h); s.addColorStop(0, a); s.addColorStop(1, b); g.fillStyle = s; g.fillRect(0, 0, w, h); };
  const paper = () => { const [g, w, h] = fit(wall), d = root.dataset.theme === 'dark'; if (d) { sky(g, w, h, '#1b2536', '#3a4c68'); ridge(g, w, h, ['#33445f', '#293850', '#202d42', '#182335', '#111a28'], 0, 5, .42); } else { sky(g, w, h, '#c9d8ea', '#eef3f8'); ridge(g, w, h, ['#b7c9de', '#9db4cf', '#819cbd', '#6684a8', '#4e6d92'], 0, 5, .42); } };
  const film = (t, far) => { const [g, w, h] = fit(vid); if (far) { sky(g, w, h, '#17324a', '#6f94a5'); ridge(g, w, h, ['#5b8294', '#416a7d', '#2c5265', '#1b3b4c', '#0f2632'], 40 + t, 5, .4); } else { sky(g, w, h, '#54708c', '#f0cfa6'); g.fillStyle = '#fff2d8'; g.beginPath(); g.arc(w * .66, h * .44, h * .075, 0, 7); g.fill(); ridge(g, w, h, ['#c9a68d', '#94868a', '#62707d', '#3d5262', '#223541'], t, 5, .52); } };
  const at = (el, fx = .5, fy = .5) => { const a = desk.getBoundingClientRect(), b = el.getBoundingClientRect(); return [b.left - a.left + b.width * fx, b.top - a.top + b.height * fy]; };
  const clock = (s) => Math.floor(s / 3600) + ':' + String(Math.floor(s / 60) % 60).padStart(2, '0') + ':' + String(Math.floor(s) % 60).padStart(2, '0');
  let t = 0, last = 0, on = false, spots;
  const measure = () => { player.style.transform = 'none'; const R = at(row, .2, .5); spots = [[0, [desk.clientWidth * .62, desk.clientHeight * .9]], [.5, null], [1.6, R], [6.7, R], [7.4, at(track, .7, .5)], [10.7, at(track, .7, .5)], [11.3, at($('#shut'))], [11.7, at($('#shut'))], [12.6, R], [END, R]]; spots[1][1] = spots[0][1]; paper(); };
  const draw = () => {
    let i = 0; while (i < spots.length - 2 && t > spots[i + 1][0]) i++; const [a, p] = spots[i], [b, q] = spots[i + 1], e = ease((t - a) / (b - a)), press = [1.9, 2.1, 7.5, 11.4, 12.75, 12.95].some((c) => t > c && t < c + .1);
    cur.style.transform = `translate(${mix(p[0], q[0], e) - 5}px,${mix(p[1], q[1], e) - 2}px) scale(${press ? .82 : 1})`; row.classList.toggle('sel', t > 1.9);
    const open = t < 11.4 ? ease((t - 2.2) / .4) : t < 13 ? 1 - ease((t - 11.45) / .3) : ease((t - 13.05) / .3); player.style.opacity = open; player.style.transform = `translateY(${(1 - open) * 18}px) scale(${.94 + open * .06})`;
    const twice = t > 12.9, jumped = t > 7.55 && !twice, s1 = clamp(Math.min(t, 7.5) - 2.45, 0, 9), s2 = clamp(Math.min(t, 11.4) - 7.6, 0, 9), mb = (s1 + s2) * 19.7;
    film(twice ? t - 13 : t - 2.5, jumped); $('#now').textContent = clock(jumped ? 4536 + s2 : twice ? Math.max(0, t - 13.1) : s1);
    u1.style.cssText = `left:0;width:${s1 ? 1 + s1 * .47 : 0}%`; u2.style.cssText = `left:70%;width:${s2 ? 1 + s2 * .47 : 0}%`; head.style.left = (jumped ? 70 + s2 * .02 : 0) + '%';
    $('#cl').textContent = twice ? 'Downloaded this time' : 'Downloaded so far'; $('#mb').textContent = (twice ? 0 : Math.round(mb)) + ' MB'; $('#cs').textContent = twice ? 'It plays from your SSD' : 'of a 4.2 GB file';
    beats.forEach((x, k) => { x.lastElementChild.style.width = clamp((t - cuts[k]) / (cuts[k + 1] - cuts[k])) * 100 + '%'; });
  };
  const tick = (n) => { if (!on) return; t = (t + Math.min(.05, (n - last) / 1000)) % END; last = n; draw(); requestAnimationFrame(tick); };
  beats.forEach((x, k) => { x.onclick = () => { t = still ? [5, 9.5, 14.5][k] : cuts[k] + (k ? .01 : 0); draw(); }; });
  seen(desk, (v) => { if (still) return; if (v && !on) { on = true; last = performance.now(); requestAnimationFrame(tick); } on = v; }, .15);
  new ResizeObserver(() => { measure(); draw(); }).observe(desk); document.fonts.ready.then(() => { measure(); draw(); }); onTheme.push(paper); if (still) t = 5; measure(); draw(); window.__desk = (v) => { on = false; t = v; draw(); };
})();
