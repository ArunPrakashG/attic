// The five layers. Each scene is worked out from its own clock t, so any moment can be shown and it loops cleanly.
import * as T from 'https://cdn.jsdelivr.net/npm/three@0.170.0/build/three.module.min.js';
const still = matchMedia('(prefers-reduced-motion:reduce)').matches, el = document.getElementById('stack3d'), stage = document.getElementById('stage'), names = document.getElementById('names'), btn = document.getElementById('play');
const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v)), mix = (a, b, t) => a + (b - a) * t, ease = (t) => t < .5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2, col = (c) => new T.Color(c);
const gl = new T.WebGLRenderer({ canvas: el, antialias: true, alpha: true }); gl.shadowMap.enabled = true; gl.shadowMap.type = T.PCFSoftShadowMap;
const scene = new T.Scene(), cam = new T.PerspectiveCamera(16, 1, 10, 200), root = new T.Group(); scene.add(root);
const sun = new T.DirectionalLight('#fff6e6', 2.6); sun.position.set(-9, 26, 13); sun.castShadow = true; sun.shadow.mapSize.set(2048, 2048); sun.shadow.bias = -.0004; sun.shadow.normalBias = .03; Object.assign(sun.shadow.camera, { left: -13, right: 13, top: 17, bottom: -17, near: 1, far: 70 });
const fill = new T.DirectionalLight('#8fd6dc', .8); fill.position.set(14, 6, -4); scene.add(sun, fill, new T.HemisphereLight('#f2ffff', '#0f4a50', 1.7));

// Building blocks ----------------------------------------------------------
const mat = (o) => new T.MeshStandardMaterial({ roughness: .62, metalness: 0, ...o });
const slabGeo = (w, h, r = .5) => { const s = new T.Shape(), a = w / 2; s.moveTo(-a + r, -a); s.lineTo(a - r, -a); s.quadraticCurveTo(a, -a, a, -a + r); s.lineTo(a, a - r); s.quadraticCurveTo(a, a, a - r, a); s.lineTo(-a + r, a); s.quadraticCurveTo(-a, a, -a, a - r); s.lineTo(-a, -a + r); s.quadraticCurveTo(-a, -a, -a + r, -a); const g = new T.ExtrudeGeometry(s, { depth: h, bevelSize: .05, bevelThickness: .05, bevelSegments: 3, curveSegments: 8 }); g.rotateX(-Math.PI / 2); g.translate(0, -h, 0); return g; };
const paint = (w, h, f) => { const c = document.createElement('canvas'); c.width = w; c.height = h; f(c.getContext('2d'), w, h); const t = new T.CanvasTexture(c); t.colorSpace = T.SRGBColorSpace; t.anisotropy = 8; return t; };
const flat = (w, d, map, o = {}) => { const m = new T.Mesh(new T.PlaneGeometry(w, d), mat({ map, ...o })); m.rotation.x = -Math.PI / 2; m.receiveShadow = true; return m; };
const LAYERS = [['Your apps', 'Editor, player, terminal'], ['The Attic folder', 'Looks like any other folder'], ['File list', 'Names, sizes and dates'], ['SSD cache', 'What you used recently'], ['Your storage', 'Cloudflare R2 or AWS S3']];
const L = LAYERS.map(([n, s]) => { const g = new T.Group(); root.add(g); const e = document.createElement('span'); e.textContent = n; const sm = document.createElement('small'); sm.textContent = s; e.append(sm); names.append(e); return { g, e, mats: [], glow: 1 }; });
const slab = (i, w, h, color, o) => { const m = new T.Mesh(slabGeo(w, h), mat({ color, ...o })); m.receiveShadow = true; L[i].g.add(m); L[i].mats.push(m.material); L[i].w = w; return m; };
const card = (i, x, z, w, d, map, up = .16) => { const b = new T.Mesh(new T.BoxGeometry(w, .1, d), mat({ color: '#dfeceb' })); b.position.set(x, up, z); const f = flat(w, d, map); f.position.set(x, up + .052, z); L[i].g.add(b, f); L[i].mats.push(b.material, f.material); };

// 1 apps: three windows
slab(0, 7.4, .2, '#f4f8f7');
const win = (body) => (g, w, h) => { g.fillStyle = '#0d3238'; g.fillRect(0, 0, w, h); g.fillStyle = '#164a51'; g.fillRect(0, 0, w, 46); for (let i = 0; i < 3; i++) { g.fillStyle = '#7fb0b2'; g.beginPath(); g.arc(28 + i * 28, 23, 8, 0, 7); g.fill(); } body(g, w, h); };
card(0, -1.35, -1.45, 4, 3.1, paint(640, 496, win((g, w, h) => { const s = g.createLinearGradient(0, 46, 0, h); s.addColorStop(0, '#f6c667'); s.addColorStop(.62, '#e98d4f'); s.addColorStop(.63, '#1d6a72'); s.addColorStop(1, '#0f4147'); g.fillStyle = s; g.fillRect(0, 46, w, h - 46); g.fillStyle = '#fff1cf'; g.beginPath(); g.arc(430, 280, 56, Math.PI, 0); g.fill(); g.fillStyle = 'rgba(8,38,43,.72)'; g.fillRect(0, h - 62, w, 62); g.fillStyle = '#fff'; g.beginPath(); g.moveTo(28, h - 46); g.lineTo(28, h - 16); g.lineTo(54, h - 31); g.fill(); g.fillStyle = '#6f9b9e'; g.fillRect(84, h - 35, 520, 8); g.fillStyle = '#ffb81f'; g.fillRect(84, h - 35, 190, 8); })));
card(0, 2.25, -1.45, 2.3, 3.1, paint(400, 540, win((g) => { for (let r = 0; r < 9; r++) { g.fillStyle = '#ffb81f'; g.fillRect(28, 78 + r * 50, 26, 22); g.fillStyle = '#cfe2e1'; g.fillRect(72, 82 + r * 50, 130 + (r * 67) % 130, 13); } })));
card(0, 0, 1.75, 6.7, 2.4, paint(960, 344, win((g) => { const c = ['#7fd0d4', '#ffffff', '#ffb81f', '#8fb7b9']; for (let r = 0; r < 7; r++) { let x = 34 + (r % 3) * 34; for (let k = 0; k < 4; k++) { const n = 60 + (r * 83 + k * 131) % 150; g.fillStyle = c[(r + k) % 4]; g.fillRect(x, 74 + r * 37, n, 13); x += n + 20; } } })));

// 2 the folder: a sheet of glass with files on it
slab(1, 7.4, .2, '#8fd3d6', { transparent: true, opacity: .42, roughness: .2 });
const icon = (c) => paint(160, 200, (g) => { g.fillStyle = '#fbfdfd'; g.fillRect(0, 0, 160, 200); g.fillStyle = c; g.fillRect(20, 24, 120, 84); g.fillStyle = '#9bb4b5'; g.fillRect(20, 128, 104, 12); g.fillRect(20, 154, 68, 12); }), icons = ['#ffb81f', '#1d7a83', '#8fb7b9', '#0b3c43'].map(icon);
for (let r = 0; r < 4; r++) for (let c = 0; c < 5; c++) card(1, -2.8 + c * 1.4, -2.45 + r * 1.65, .95, 1.2, icons[(r * 3 + c * 7) % 4], .1);

// 3 the list: rows of names, sizes and dates, with a band that reads through them
slab(2, 7.4, .2, '#1b6a72');
const rows = flat(6.8, 6.8, paint(1024, 1024, (g) => { g.fillStyle = '#1b6a72'; g.fillRect(0, 0, 1024, 1024); for (let r = 0; r < 24; r++) { const y = 20 + r * 42; g.fillStyle = r % 2 ? '#1f747d' : '#1b6a72'; g.fillRect(0, y - 9, 1024, 42); g.fillStyle = '#d5eceb'; g.fillRect(24, y, 200 + (r * 97) % 240, 15); g.fillStyle = '#86bfc3'; g.fillRect(590, y, 70 + (r * 41) % 60, 15); g.fillRect(790, y, 170, 15); } })); rows.position.y = .06; L[2].g.add(rows); L[2].mats.push(rows.material);
const band = new T.Mesh(new T.PlaneGeometry(6.8, .56), new T.MeshBasicMaterial({ color: '#ffb81f', transparent: true, opacity: 0, depthWrite: false })); band.rotation.x = -Math.PI / 2; band.position.y = .09; L[2].g.add(band);

// 4 the cache: a plate that can grow, 14 x 14 places, the inner 10 x 10 in normal use
const N = 14, GAP = .56, box = new T.BoxGeometry(1, 1, 1), M = new T.Matrix4(), Q = new T.Quaternion(), pos = new T.Vector3(), scl = new T.Vector3(), tmp = col('#000');
const plate = slab(3, 8.2, .3, '#0f4c54'), inner = [], outer = []; for (let i = 0; i < N * N; i++) { const x = i % N, z = Math.floor(i / N); (x > 1 && x < 12 && z > 1 && z < 12 ? inner : outer).push(i); }
const spot = (i) => new T.Vector3((i % N - 6.5) * GAP, .1, (Math.floor(i / N) - 6.5) * GAP);
const wells = new T.InstancedMesh(box, mat({ color: '#1a6169' }), N * N), tiles = new T.InstancedMesh(box, mat({ color: '#ffb81f', emissive: '#7a4b00', emissiveIntensity: .55 }), N * N); tiles.castShadow = true; tiles.receiveShadow = wells.receiveShadow = true; L[3].g.add(wells, tiles); L[3].mats.push(wells.material, tiles.material);
const lit = new Float32Array(N * N), room = new Float32Array(N * N);

// 5 storage: 8 x 8 blocks of 1 MB, each made of smaller files
slab(4, 11, .35, '#dbe9e8'); const K = 8, KG = 1.28, bspot = (i) => new T.Vector3((i % K - 3.5) * KG, .32, (Math.floor(i / K) - 3.5) * KG);
const lid = paint(256, 256, (g) => { g.fillStyle = '#5f9da2'; g.fillRect(0, 0, 256, 256); const c = ['#7fb7bb', '#6eaaaf', '#8cc2c5', '#76b0b4']; for (let i = 0; i < 16; i++) { g.fillStyle = c[(i * 7 + (i >> 2)) % 4]; g.fillRect(8 + (i % 4) * 61, 8 + (i >> 2) * 61, 56, 56); } });
const sideM = mat({ color: '#4d8b91' }), blocks = new T.InstancedMesh(box, [sideM, sideM, mat({ map: lid }), sideM, sideM, sideM], K * K); blocks.castShadow = blocks.receiveShadow = true; L[4].g.add(blocks); L[4].mats.push(sideM, blocks.material[2]);
const lift = new Float32Array(K * K), full = new Float32Array(K * K).fill(1);
for (const l of L) l.base = l.mats.map((m) => m.color.clone());

// pieces in flight, requests, and the lines at the corners
const MAX = 1400, pieces = new T.InstancedMesh(box, mat({ color: '#fff', emissive: '#4a3000', emissiveIntensity: .5 }), MAX); pieces.castShadow = true; pieces.frustumCulled = false; root.add(pieces); let used = 0; const AMBER = col('#ffb81f'), WHITE = col('#ffffff');
const put = (p, s, c = AMBER, flatY = .55) => { if (used < MAX) { pieces.setMatrixAt(used, M.compose(p, Q.identity(), scl.set(s, s * flatY, s))); pieces.setColorAt(used++, c); } };
const lineGeo = new T.BufferGeometry().setAttribute('position', new T.BufferAttribute(new Float32Array(4 * 2 * 3), 3)); const wires = new T.LineSegments(lineGeo, new T.LineDashedMaterial({ color: '#7fb0b2', dashSize: .16, gapSize: .16, transparent: true, opacity: .7 })); wires.frustumCulled = false; root.add(wires);

// Scenes --------------------------------------------------------------------
const Y = [0, 0, 0, 0, 0], at = (layer, v) => new T.Vector3(v.x, v.y + Y[layer], v.z), app = (i) => new T.Vector3(-2.9 + (i % 7) * .5, .35, -2.3 + (Math.floor(i / 7) % 4) * .5);
const go = (a, b, t, s = .46, c) => { if (t > 0 && t < 1.12) for (let k = 0; k < 5; k++) { const u = t - k * .032; if (u > 0 && u < 1) put(pos.lerpVectors(a, b, ease(u)), s * (1 - k * .19), c); } }; // a piece and its tail
const ask = (t0, t, to, speed = .34) => { for (let i = 0; i < to; i++) go(at(i, new T.Vector3(3.1, .2, 3.1)), at(i + 1, new T.Vector3(3.1, .2, 3.1)), (t - t0 - i * speed) / speed, .3, WHITE); }; // a request going down, layer by layer
const FILE = []; for (let z = 4; z < 8; z++) for (let x = 3; x < 11; x++) FILE.push(z * N + x); const isFile = new Set(FILE), usual = inner.filter((i) => !isFile.has(i) && (i * 37 + (i >> 3) * 11) % 9 < 4), src = [61, 47, 58, 31, 52, 39, 50, 44];
const wants = new Float32Array(N * N), base = () => { wants.fill(0); for (const i of usual) wants[i] = 1; };
const fetchFile = (t, t0, step, keepUp = true) => FILE.forEach((c, i) => { const s = t0 + (i ? .7 + i * step : 0); if (t > s && t < s + .3) up[src[i % 8]] = .25; go(at(4, bspot(src[i % 8])), at(3, spot(c)), (t - s) / .95); if (t > s + .95) wants[c] = 1; if (keepUp) go(at(3, spot(c)), at(0, app(i)), (t - s - 1.05) / .9, .34); });
const up = new Float32Array(K * K); let grow = 0;
const SCENES = [
  { p: 9, pose: { gap: 1.75, far: 2.5, y: 0, zoom: 1 }, on: [1, 1, 1, 1, 1], run(t) { base(); fetchFile(t, .4, .1); if (t > 7.6) FILE.forEach((i) => { wants[i] = 0; }); } },
  { p: 9, pose: { gap: 2.45, far: 3.3, y: 0, zoom: .88 }, on: [1, 1, 1, 1, 1], run(t) { base(); ask(.3, t, 4); fetchFile(t, 1.9, .09); if (t > 8.4) FILE.forEach((i) => { wants[i] = 0; }); } },
  { p: 5, pose: { gap: 2.7, far: 3.3, y: 3.3, zoom: 1.12 }, on: [1, 1, 1, .35, .25], run(t) { base(); ask(.3, t, 2); const s = clamp((t - 1) / 1.1); band.material.opacity = Math.sin(s * Math.PI) > 0 && s < 1 ? .55 : 0; band.position.z = mix(-3.2, 3.2, s); for (let i = 0; i < 20; i++) go(at(2, new T.Vector3(-2.8 + (i % 5) * 1.4, .15, -2.45 + Math.floor(i / 5) * 1.65)), at(1, new T.Vector3(-2.8 + (i % 5) * 1.4, .25, -2.45 + Math.floor(i / 5) * 1.65)), (t - 1.3 - i * .05) / .7, .5, WHITE); } },
  { p: 9, pose: { gap: 2.1, far: 5.2, y: -1.4, zoom: .98 }, on: [.8, .5, .5, 1, 1], run(t) { base(); ask(.2, t, 4); fetchFile(t, 1.7, .13); if (t > 8.2) FILE.forEach((i) => { wants[i] = 0; }); } },
  { p: 7.5, pose: { gap: 1.9, far: 5.6, y: -2.6, zoom: 1.02 }, on: [.4, .35, .35, 1, 1], run(t) { base(); ask(0, t, 4, .22); [60, 47].forEach((b, j) => { const s = 1 + j * 1.5; if (t > s && t < s + 3.4) up[b] = 1.15; const o = bspot(b); for (let i = 0; i < 16; i++) { const from = at(4, new T.Vector3(o.x + (i % 4 - 1.5) * .28, 1.75, o.z + ((i >> 2) - 1.5) * .28)), c = FILE[j * 16 + i]; const u = (t - s - .75 - i * .02) / 1.5; go(from, at(3, spot(c)), u, .3); if (u >= 1) wants[c] = 1; } }); if (t > 6.9) FILE.forEach((i) => { wants[i] = 0; }); } },
  { p: 4.5, pose: { gap: 2.3, far: 3.6, y: 2, zoom: 1.06 }, on: [1, .6, .5, 1, .22], run(t) { base(); FILE.forEach((c, i) => { wants[c] = 1; const u = (t - 1.35 - i * .012) / .85; go(at(3, spot(c)), at(0, app(i)), u, .36); }); ask(.3, t, 3); } },
  { p: 8, pose: { gap: 2.3, far: 3.8, y: -1, zoom: .96 }, on: [1, .6, .6, 1, 1], run(t) { base(); full[36] = clamp((t - 3.9) / 1) * (t < 7.5 ? 1 : 0); for (let i = 0; i < 16; i++) { const c = FILE[i], a = (t - .3 - i * .04) / .9; go(at(0, app(i)), at(3, spot(c)), a, .36); if (a >= 1 && t < 7.4) wants[c] = 1; go(at(3, spot(c)), at(4, bspot(36)), (t - 2.7 - i * .07) / 1.1, .32); } } },
  { p: 10, pose: { gap: 2.2, far: 4, y: -2.2, zoom: 1.02 }, on: [.45, .35, .35, 1, .8], run(t) { base(); for (const i of inner) wants[i] = 1; grow = t > 3.6 && t < 9.3 ? 1 : 0; FILE.forEach((c, i) => { const s = .5 + i * .06; if (t > s - .3 && t < s + .95) wants[c] = 0; go(at(4, bspot(src[i % 8])), at(3, spot(c)), (t - s) / .95); }); outer.forEach((c, i) => { const s = 4.3 + i * .03; go(at(4, bspot((i * 13) % 64)), at(3, spot(c)), (t - s) / .95); if (t > s + .95 && t < 9.2) wants[c] = 1; }); } },
];
const MOMENT = [3, 4, 1.7, 3.9, 2.35, 1.95, 3.5, 5.6];

// Drawing --------------------------------------------------------------------
let W, HT, phone, idx = 0, t = 0, last = 0, playing = !still, px = 0, py = 0, mx = 0, my = 0, room1 = 0, dirty = true; const pose = { ...SCENES[0].pose }, secs = [...document.querySelectorAll('[data-scene]')], story = document.querySelector('.story');
const size = () => { W = stage.clientWidth; HT = stage.clientHeight; phone = innerWidth <= 900; gl.setPixelRatio(Math.min(devicePixelRatio, 2)); gl.setSize(W, HT, false); cam.aspect = W / HT; dirty = true; };
const which = () => { const line = innerHeight * (phone ? .78 : .56); let k = 0; for (const s of secs) if ((phone ? s.querySelector('.copy') : s).getBoundingClientRect().top < line) k = +s.dataset.scene; return k; };
function draw(dt) {
  const S = SCENES[idx], f = still || !dt ? 1 : 1 - Math.exp(-dt * 4.2);
  for (const k of ['gap', 'far', 'y', 'zoom']) pose[k] = mix(pose[k], S.pose[k], f);
  Y[2] = 0; Y[1] = pose.gap; Y[0] = pose.gap * 2; Y[3] = -pose.gap; Y[4] = -pose.gap - pose.far; const c0 = (Y[0] + Y[4]) / 2; for (let i = 0; i < 5; i++) { Y[i] -= c0; L[i].g.position.y = Y[i]; }
  up.fill(0); full.fill(1); band.material.opacity = 0; grow = 0; used = 0; S.run(t);
  const q = still || !dt ? 1 : 1 - Math.exp(-dt * 9); room1 = mix(room1, grow, q * .6); plate.scale.set(mix(6.2, 8.4, room1) / 8.2, 1, mix(6.2, 8.4, room1) / 8.2);
  for (let i = 0; i < N * N; i++) { const p = spot(i), o = Math.max(Math.abs(i % N - 6.5), Math.abs(Math.floor(i / N) - 6.5)) > 5 ? clamp(room1 * 1.6 - .6) : 1; lit[i] = mix(lit[i], wants[i], q); wells.setMatrixAt(i, M.compose(pos.set(p.x, .06, p.z), Q.identity(), scl.set(.44 * o + .0001, .04, .44 * o + .0001))); const v = lit[i] < .02 ? .0001 : lit[i]; tiles.setMatrixAt(i, M.compose(pos.set(p.x, .06 + .11 * v, p.z), Q.identity(), scl.set(.44 * v, .22 * v, .44 * v))); }
  for (let i = 0; i < K * K; i++) { lift[i] = mix(lift[i], up[i], q * .7); const p = bspot(i), v = Math.max(.0001, full[i]); blocks.setMatrixAt(i, M.compose(pos.set(p.x, .05 + .28 * v + lift[i], p.z), Q.identity(), scl.set(1.08 * v, .52 * v, 1.08 * v))); }
  pieces.count = used; if (pieces.instanceColor) pieces.instanceColor.needsUpdate = true; for (const m of [wells, tiles, blocks, pieces]) m.instanceMatrix.needsUpdate = true;
  L.forEach((l, i) => { l.glow = mix(l.glow, S.on[i], f); l.mats.forEach((m, k) => m.color.copy(l.base[k]).lerp(tmp.set('#0d434a'), (1 - l.glow) * .8)); });
  const a = lineGeo.attributes.position; [[-3.4, -3.4], [3.4, -3.4], [-3.4, 3.4], [3.4, 3.4]].forEach(([x, z], i) => { a.setXYZ(i * 2, x, Y[0] - .2, z); a.setXYZ(i * 2 + 1, x, Y[4], z); }); a.needsUpdate = true; wires.computeLineDistances();
  // camera: the whole stack fits the free part of the screen, then each scene moves in a little
  px = mix(px, mx, .05); py = mix(py, my, .05); const az = Math.PI / 4 + px * .22 + (still ? 0 : Math.sin(last / 9000) * .05), elv = .56 + py * .08, wide = phone ? W * .68 : W * .44, tall = phone ? HT * .42 : HT * .9, needW = 15.6, needH = (Y[0] - Y[4]) * .85 + 10, unit = Math.max(needW / wide, needH / tall) / pose.zoom, dist = unit * HT / 2 / Math.tan(cam.fov * Math.PI / 360);
  const ty = pose.y * (phone ? .8 : 1); cam.position.set(Math.sin(az) * Math.cos(elv) * dist, ty + Math.sin(elv) * dist, Math.cos(az) * Math.cos(elv) * dist); cam.lookAt(0, ty, 0);
  cam.setViewOffset(W, HT, (.5 - (phone ? .4 : .64)) * W, (.5 - (phone ? .285 : .5)) * HT, W, HT);
  gl.render(scene, cam);
  L.forEach((l, i) => { const h = i === 3 ? mix(6.2, 8.4, room1) / 2 : l.w / 2; pos.set(h, Y[i] - .1, -h).applyAxisAngle(T.Object3D.DEFAULT_UP, 0).project(cam); const x = (pos.x + 1) / 2 * W + 6, y = (1 - pos.y) / 2 * HT; const lim = W - l.e.offsetWidth - (phone ? 6 : 16); l.e.style.transform = 'translate(' + Math.min(x, lim) + 'px,' + (y - 10) + 'px)'; l.e.style.opacity = y < (phone ? 60 : 84) || y > HT * (phone ? .5 : .97) ? 0 : S.on[i] > .5 ? 1 : .4; });
}
function tick(now) {
  requestAnimationFrame(tick); const dt = Math.min(.05, (now - last) / 1000); last = now; const r = story.getBoundingClientRect(); if (document.hidden || r.bottom < 0) return;
  const k = which(); if (k !== idx) { idx = k; t = still ? MOMENT[k] : 0; dirty = true; } if (playing) { t += dt; if (t > SCENES[idx].p) t = 0; } if (playing || dirty) { draw(still ? 0 : dt); if (still) dirty = false; }
}
btn.hidden = false; btn.onclick = () => { playing = !playing; btn.textContent = playing ? 'Pause motion' : 'Play motion'; dirty = !playing; }; if (still) { btn.textContent = 'Play motion'; t = MOMENT[0]; }
if (matchMedia('(hover:hover)').matches && !still) addEventListener('pointermove', (e) => { mx = e.clientX / innerWidth - .5; my = e.clientY / innerHeight - .5; });
new ResizeObserver(size).observe(stage); size(); base(); requestAnimationFrame(tick);
window.__layers = { show: (k) => { playing = false; dirty = false; idx = k; t = MOMENT[k]; for (let i = 0; i < 60; i++) { last += 16; draw(.05); } } };
