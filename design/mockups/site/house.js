// The 3D house: a crammed room, and an attic above it that never ends.
{
const T = THREE, W = 12, D = 7, L = 6, FLOORS = 34, HX = 3.7, HZ = 0.7;
const still = matchMedia('(prefers-reduced-motion:reduce)').matches;
const canvas = document.getElementById('house');
let gl;
try { gl = new T.WebGLRenderer({ canvas, antialias: true, alpha: true, powerPreference: 'high-performance' }); } catch { document.body.classList.add('open'); }
if (gl) {
gl.shadowMap.enabled = true; gl.shadowMap.type = T.PCFSoftShadowMap; gl.setClearColor(0, 0);
const scene = new T.Scene(), cam = new T.PerspectiveCamera(26, 1, 1, 400), col = (c) => new T.Color(c);
const rnd = ((s) => () => ((s = Math.imul(s ^ s >>> 15, s | 1), s ^= s + Math.imul(s ^ s >>> 7, s | 61), (s ^ s >>> 14) >>> 0) / 4294967296))(20261228);
const pick = (a) => a[Math.floor(rnd() * a.length)], clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v)), mix = (a, b, t) => a + (b - a) * t;
const ease = (t) => t < .5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2;

const hemi = new T.HemisphereLight('#fff3ea', '#d97a86', 2.1), sun = new T.DirectionalLight('#fff0d8', 2.5);
sun.castShadow = true; sun.shadow.mapSize.set(2048, 2048); sun.shadow.bias = -.0006; sun.shadow.normalBias = .03;
Object.assign(sun.shadow.camera, { left: -17, right: 17, top: 17, bottom: -17, near: 1, far: 60 });
scene.add(hemi, sun, sun.target); scene.fog = new T.Fog('#2a0e33', 60, 170);

// Rooms -------------------------------------------------------------------
const ROOMS = [
  { wall: '#f26a52', side: '#ffe9dc', floor: '#9c4450', line: '#e35a44' }, { wall: '#ffd36e', side: '#ffe9dc', floor: '#c9804a', line: '#f7c455' },
  { wall: '#fbf1e4', side: '#ffe9dc', floor: '#c9804a', line: '#f1e0cd' }, { wall: '#ffb3a0', side: '#ffe9dc', floor: '#b86c43', line: '#fba48f' },
  { wall: '#8e4a78', side: '#e9b9c4', floor: '#a35a48', line: '#83406d' }, { wall: '#5c2a5c', side: '#a8658c', floor: '#8a4650', line: '#532452' },
];
const room = (i) => ROOMS[Math.min(i, 5)];
const parts = [], part = (x, y, z, w, h, d, c) => parts.push([x, y, z, w, h, d, c]);
const wood = '#8a4b32', dark = '#3a0a20';
for (let i = 0; i < FLOORS; i++) {
  const y = i * L, r = room(i), x0 = HX - 1.15, x1 = HX + 1.15, z0 = HZ - 1.1, z1 = HZ + 1.1, t = .36;
  if (i === 0) part(0, y - t / 2, 0, W + .6, t, D, r.floor);
  else {
    part((-W / 2 - .3 + x0) / 2, y - t / 2, 0, x0 + W / 2 + .3, t, D, r.floor); part((x1 + W / 2 + .3) / 2, y - t / 2, 0, W / 2 + .3 - x1, t, D, r.floor);
    part(HX, y - t / 2, (-D / 2 + z0) / 2, x1 - x0, t, z0 + D / 2, r.floor); part(HX, y - t / 2, (z1 + D / 2) / 2, x1 - x0, t, D / 2 - z1, r.floor);
  }
  part(-W / 2 - .15, y + L / 2 - t / 2, 0, .3, L - t, D, r.side); part(W / 2 + .15, y + L / 2 - t / 2, 0, .3, L - t, D, r.side);
  // the ladder up
  for (const s of [-.42, .42]) part(HX + s, y + L / 2 + .1, HZ - .55, .12, L + .7, .14, wood);
  for (let k = 0; k < 11; k++) part(HX, y + .5 + k * .56, HZ - .55, .84, .09, .11, wood);
  if (i) for (const by of [1.35, 2.95, 4.45]) part(-1.75, y + by, -2.6, 7.7, .13, 1.5, wood);
  if (i) for (const bx of [-5.55, -1.75, 2.05]) for (const bz of [-1.93, -3.3]) part(bx, y + 2.4, bz, .13, 4.8, .13, wood);
  part(-.6, y + L - .85, .9, .05, 1, .05, dark);
}
// the desk downstairs
part(-3.5, 1.62, -1.9, 3.6, .16, 1.7, '#ffd9a8'); for (const x of [-5.1, -1.9]) part(x, .8, -1.9, .16, 1.6, 1.5, '#ffd9a8');
part(-3.7, 1.8, -2.1, .8, .12, .5, dark); part(-3.7, 2.05, -2.2, .14, .5, .12, dark); part(-3.7, 2.85, -2.2, 2.1, 1.3, .12, dark); part(-2.25, 2.18, -2.1, .5, 1, .95, '#fff4ec');
part(-3.7, 1.74, -1.35, 1.2, .07, .4, '#fff4ec'); part(-3.6, .95, -.2, 1.1, .15, 1, '#e8432e'); part(-3.6, 1.65, .28, 1.1, 1.3, .13, '#e8432e'); part(-3.6, .47, -.2, .16, .9, .16, dark);
const cube = new T.BoxGeometry(1, 1, 1), M = new T.Matrix4(), Q = new T.Quaternion(), UP = new T.Vector3(0, 1, 0), V = (x, y, z) => new T.Vector3(x, y, z);
const solid = new T.InstancedMesh(cube, new T.MeshLambertMaterial(), parts.length);
parts.forEach(([x, y, z, w, h, d, c], i) => { solid.setMatrixAt(i, M.compose(V(x, y, z), Q.identity(), V(w, h, d))); solid.setColorAt(i, col(c)); });
solid.castShadow = solid.receiveShadow = true; solid.frustumCulled = false; scene.add(solid);

// Things drawn on canvas: walls, labels, clouds ---------------------------
const paint = (w, h, f) => { const c = document.createElement('canvas'); c.width = w; c.height = h; f(c.getContext('2d'), w, h); const t = new T.CanvasTexture(c); t.colorSpace = T.SRGBColorSpace; t.anisotropy = 4; return t; };
const wallArt = (i) => paint(1024, 512, (g, w, h) => {
  const r = room(i); g.fillStyle = r.wall; g.fillRect(0, 0, w, h); g.fillStyle = r.line;
  if (i === 0) for (let x = 0; x < w; x += 64) g.fillRect(x, 0, 32, h);
  else for (let y = 0; y < h; y += 46) g.fillRect(0, y, w, 4);
  if (i === 0) { g.fillStyle = '#c94736'; g.fillRect(0, h - 40, w, 40); }
  const lamp = g.createRadialGradient(462, 130, 10, 462, 130, 430); lamp.addColorStop(0, 'rgba(255,244,205,.85)'); lamp.addColorStop(.4, 'rgba(255,238,190,.3)'); lamp.addColorStop(1, 'rgba(255,238,190,0)');
  g.fillStyle = lamp; g.fillRect(0, 0, w, h);
  // a round window by the ladder
  const night = i > 3, x = 905, y = 175, R = 62; g.fillStyle = '#8a4b32'; g.beginPath(); g.arc(x, y, R + 11, 0, 7); g.fill();
  g.fillStyle = night ? '#1d0a26' : '#ffe7f0'; g.beginPath(); g.arc(x, y, R, 0, 7); g.fill();
  g.save(); g.clip(); g.fillStyle = night ? '#fff4ec' : '#fff'; if (night) for (let k = 0; k < 9; k++) g.fillRect(x - 55 + (k * 47) % 110, y - 50 + (k * 71) % 100, 4, 4); else { g.beginPath(); g.ellipse(x - 14, y + 30, 48, 22, 0, 0, 7); g.ellipse(x + 26, y + 12, 34, 24, 0, 0, 7); g.fill(); } g.restore();
  g.fillStyle = '#8a4b32'; g.fillRect(x - 4, y - R, 8, R * 2); g.fillRect(x - R, y - 4, R * 2, 8);
});
const wallGeo = new T.PlaneGeometry(W, L - .36), wallMats = ROOMS.map((_, i) => new T.MeshLambertMaterial({ map: wallArt(i) }));
for (let i = 0; i < FLOORS; i++) { const m = new T.Mesh(wallGeo, wallMats[Math.min(i, 5)]); m.position.set(0, i * L + (L - .36) / 2, -D / 2 + .01); m.receiveShadow = true; scene.add(m); }
const back = new T.Mesh(new T.BoxGeometry(W + .6, FLOORS * L, .25), new T.MeshLambertMaterial({ color: '#ffe9dc' })); back.position.set(0, FLOORS * L / 2, -D / 2 - .14); scene.add(back);

// Lamps
const glowTex = paint(256, 256, (g) => { const r = g.createRadialGradient(128, 128, 4, 128, 128, 128); r.addColorStop(0, 'rgba(255,240,190,.95)'); r.addColorStop(.25, 'rgba(255,226,150,.4)'); r.addColorStop(1, 'rgba(255,220,140,0)'); g.fillStyle = r; g.fillRect(0, 0, 256, 256); });
const bulbs = new T.InstancedMesh(new T.SphereGeometry(.2, 16, 12), new T.MeshBasicMaterial({ color: '#fff3c4', fog: false }), FLOORS), shades = new T.InstancedMesh(new T.ConeGeometry(.62, .5, 20, 1, true), new T.MeshLambertMaterial({ color: '#e8432e', side: T.DoubleSide }), FLOORS);
const glowMat = new T.SpriteMaterial({ map: glowTex, depthWrite: false, transparent: true, opacity: .75, blending: T.AdditiveBlending });
for (let i = 0; i < FLOORS; i++) { const y = i * L + L - 1.75; bulbs.setMatrixAt(i, M.makeTranslation(-.6, y, .9)); shades.setMatrixAt(i, M.makeTranslation(-.6, y + .24, .9)); const s = new T.Sprite(glowMat); s.position.set(-.6, y, 1); s.scale.setScalar(4.2); scene.add(s); }
bulbs.frustumCulled = shades.frustumCulled = false; scene.add(bulbs, shades);

// Boxes -------------------------------------------------------------------
const BOX = ['#d9975a', '#d9975a', '#e2a468', '#c98548', '#e8432e', '#fff4ec', '#ffd36e', '#7fc4c0', '#ff9db8', '#5c2a5c'];
const slots = (i, rows = [.06, 1.415, 3.015, 4.515]) => { const out = []; for (const by of rows) { let x = -5.4; while (x < 1.4) { const w = mix(.85, 1.5, rnd()), top = by > 4 ? .9 : 1.3, h = mix(.7, top, rnd()); if (x + w > 2) break; out.push({ p: V(x + w / 2, i * L + by + h / 2, -2.55 + rnd() * .2), s: V(w, h, 1.05), r: (rnd() - .5) * .12 }); x += w + mix(.05, .3, rnd()); } } return out; };
const boxes = [], up1 = slots(1), up2 = slots(2), price = slots(3), goal = [...up1, ...up2];
// the crammed room: columns of boxes from floor to ceiling
const cram = []; const cols = [[2.35, 1], [.75, .8]];
for (const [z] of cols) for (let c = 0; c < 8; c++) { let y = 0; const x = -5.15 + c * 1.45; while (true) { const h = mix(.95, 1.4, rnd()); if (y + h > 5.35) break; cram.push({ p: V(x + (rnd() - .5) * .12, y + h / 2, z + (rnd() - .5) * .15), s: V(1.36, h, 1.3), r: (rnd() - .5) * .1 }); y += h; } }
cram.sort((a, b) => b.p.y - a.p.y || b.p.z - a.p.z);
const flying = cram.map((from, k) => ({ from, to: goal[k] || null, c: pick(BOX) }));
goal.slice(cram.length).forEach((to) => flying.push({ from: null, to, c: pick(BOX) }));
flying.forEach((f) => boxes.push(f)); const P0 = boxes.length; price.sort((a, b) => a.p.y - b.p.y || a.p.x - b.p.x); price.forEach((s) => boxes.push({ to: s, c: pick(BOX) }));
const S0 = boxes.length; for (let i = 4; i < FLOORS; i++) slots(i).forEach((s) => { if (rnd() > .12) boxes.push({ to: s, c: pick(BOX) }); });
const tapeGeo = new T.BoxGeometry(.17, 1.012, 1.012), tagGeo = new T.PlaneGeometry(.34, .26); tagGeo.translate(-.25, .16, .511);
const boxM = new T.InstancedMesh(cube, new T.MeshLambertMaterial(), boxes.length), tapeM = new T.InstancedMesh(tapeGeo, new T.MeshLambertMaterial({ color: '#f3cf9b' }), boxes.length), tagM = new T.InstancedMesh(tagGeo, new T.MeshLambertMaterial({ color: '#fffaf5' }), boxes.length);
tapeM.instanceMatrix = tagM.instanceMatrix = boxM.instanceMatrix;
for (const m of [boxM, tapeM, tagM]) { m.frustumCulled = false; m.receiveShadow = true; scene.add(m); } boxM.castShadow = true;
const E = new T.Euler(), put = (i, p, s, ry, k = 1, rz = 0) => { boxM.setMatrixAt(i, M.compose(p, Q.setFromEuler(E.set(0, ry, rz)), V(s.x * k, s.y * k, s.z * k))); boxM.instanceMatrix.needsUpdate = true; };
boxes.forEach((b, i) => { boxM.setColorAt(i, col(b.c)); if (i >= S0) put(i, b.to.p, b.to.s, b.to.r); });
const route = (from, to) => { const up = to.y > from.y, a = Math.floor(from.y / L), b = Math.floor(to.y / L), pts = [from.clone()]; pts.push(V(HX, up ? (a + 1) * L - 1.3 : a * L + 1.5, HZ + .45)); for (let i = up ? a + 1 : a; up ? i < b : i > b + 1; i += up ? 1 : -1) pts.push(V(HX, i * L + (up ? 2 : -2), HZ + .45)); pts.push(V(HX, up ? b * L + 1.5 : (b + 1) * L - 1.4, HZ + .5)); pts.push(to.clone()); return new T.CatmullRomCurve3(pts, false, 'centripetal'); };
let moving = [];
const settle = () => flying.forEach((f, i) => f.to ? put(i, f.to.p, f.to.s, f.to.r) : put(i, f.from.p, f.from.s, 0, 0));
if (still) settle(); else flying.forEach((f, i) => f.from ? put(i, f.from.p, f.from.s, f.from.r) : put(i, f.to.p, f.to.s, 0, 0));

// The size gauge on the wall downstairs
let gaugeTex; const gauge = new T.Mesh(new T.PlaneGeometry(3.3, 1.95), new T.MeshLambertMaterial()); gauge.position.set(1.15, 2.75, -D / 2 + .06); scene.add(gauge);
const drawGauge = (full) => { gaugeTex?.dispose(); gauge.material.map = gaugeTex = paint(660, 390, (g, w, h) => { g.fillStyle = '#3a0a20'; g.fillRect(0, 0, w, h); g.fillStyle = '#fff4ec'; g.fillRect(16, 16, w - 32, h - 32); g.fillStyle = '#3a0a20'; g.font = '700 62px "Familjen Grotesk",sans-serif'; g.fillText('This PC', 48, 104); g.font = '600 44px "Familjen Grotesk",sans-serif'; g.fillText(Math.round(mix(180, 500, full)) + ' of 500 GB', 48, 318); g.fillRect(48, 150, w - 96, 88); g.fillStyle = '#ffe2d6'; g.fillRect(56, 158, w - 112, 72); g.fillStyle = full > .9 ? '#e8432e' : '#2f8f8a'; g.fillRect(56, 158, (w - 112) * mix(.36, 1, full), 72); }); gauge.material.needsUpdate = true; };
drawGauge(still ? 0 : 1); document.fonts?.ready.then(() => { drawGauge(lastFull); });
let lastFull = still ? 0 : 1;

// Files for the demo ------------------------------------------------------
const FILE_SPOTS = { pdf: [-4.65, 1.12, .95, '#fff4ec', 'invoice.pdf'], mp4: [-3.05, 1.5, 1.15, '#e8432e', 'holiday.mp4'], src: [-1.2, 1.35, 1.35, '#7fc4c0', 'project'], zip: [.75, 1.6, 1.5, '#d9975a', 'archive.zip'] };
const files = {}, DOWN = [-.4, 1.5];
for (const [id, [x, w, h, c, name]] of Object.entries(FILE_SPOTS)) {
  const face = paint(512, Math.round(512 * h / w), (g, cw, ch) => { g.fillStyle = c; g.fillRect(0, 0, cw, ch); g.fillStyle = 'rgba(58,10,32,.14)'; g.fillRect(0, 0, cw, ch * .13); g.fillStyle = '#fffaf5'; g.fillRect(34, ch * .32, cw - 68, 130); g.fillStyle = '#3a0a20'; g.font = '700 ' + (name.length > 9 ? 76 : 96) + 'px "Familjen Grotesk",sans-serif'; g.textAlign = 'center'; g.fillText(name, cw / 2, ch * .32 + 92, cw - 90); });
  const side = new T.MeshLambertMaterial({ color: c }), front = new T.MeshLambertMaterial({ map: face });
  const m = new T.Mesh(new T.BoxGeometry(w, h, 1.15), [side, side, side, side, front, side]); m.castShadow = m.receiveShadow = true;
  const home = V(x, L + h / 2, 2.1); m.position.copy(home); scene.add(m); files[id] = { m, home, h, spot: -1 };
}
const sail = (m, to, dur, after) => { const curve = route(m.position.clone(), to); moving.push({ t0: now, dur, step: (t) => { m.position.copy(curve.getPoint(ease(t))); m.rotation.y = Math.sin(t * Math.PI) * .9; }, after }); };
hooks.down = (id) => { const f = files[id], used = Object.values(files).map((o) => o.spot); f.spot = used.includes(0) ? 1 : 0; sail(f.m, V(DOWN[f.spot], f.h / 2, 2.1), still ? 1 : 950); };
hooks.up = (id) => { const f = files[id]; f.spot = -1; sail(f.m, f.home, still ? 1 : 1200); };

// Floor 3 fills with the cost slider
let want = 0; const shown = price.map(() => 0);
hooks.fill = (gb) => { want = clamp(Math.log(gb / 8) / Math.log(500)) * price.length; }; cost();

// Props: a clock on floor 2, a piggy bank on floor 3, a cat on floor 4 -----
const lam = (c) => new T.MeshLambertMaterial({ color: c }), add = (geo, c, x, y, z, sx = 1, sy = 1, sz = 1, g = scene) => { const m = new T.Mesh(geo, typeof c === 'string' ? lam(c) : c); m.position.set(x, y, z); m.scale.set(sx, sy, sz); m.castShadow = m.receiveShadow = true; g.add(m); return m; };
const ball = new T.SphereGeometry(1, 28, 20), disc = new T.CylinderGeometry(1, 1, .16, 40); disc.rotateX(Math.PI / 2);
const cy = 2 * L; add(disc, '#3a0a20', -4.2, cy + 1.35, 1.6, 1.32, 1.32, 1.6); add(disc, '#fff4ec', -4.2, cy + 1.35, 1.7, 1.12, 1.12, 1.6);
for (const s of [-1, 1]) { add(cube, '#3a0a20', -4.2 + s * .7, cy + .2, 1.55, .2, .5, .2).rotation.z = s * .5; add(ball, '#e8432e', -4.2 + s * .75, cy + 2.65, 1.6, .42, .34, .34); }
const hand = (len, c, z) => { const g = new T.Group(); g.position.set(-4.2, cy + 1.35, z); add(cube, c, 0, len / 2, 0, .1, len, .05, g); scene.add(g); return g; }, minute = hand(.92, '#3a0a20', 1.9), second = hand(1, '#e8432e', 1.96);
const pig = new T.Group(); pig.position.set(-3.9, 3 * L + 1.05, 1.7); scene.add(pig); const pk = '#ff7f9f';
add(ball, pk, 0, 0, 0, 1.15, .86, .82, pig); add(ball, pk, 1, .16, .1, .56, .55, .55, pig); const nose = add(new T.CylinderGeometry(.24, .26, .26, 20), '#f2607f', 1.52, .1, .16, 1, 1, 1, pig); nose.rotation.z = Math.PI / 2;
for (const [x, z] of [[-.6, .42], [.5, .42], [-.6, -.42], [.5, -.42]]) add(new T.CylinderGeometry(.18, .16, .5, 12), '#f2607f', x, -.78, z, 1, 1, 1, pig);
for (const z of [-.25, .38]) add(new T.ConeGeometry(.2, .36, 4), '#f2607f', .92, .74, z, 1, 1, 1, pig); add(cube, dark, 0, .85, 0, .6, .05, .1, pig); add(ball, dark, 1.22, .32, .56, .06, .08, .05, pig);
const coin = add(disc, '#ffd36e', -3.9, 3 * L + 2.9, 1.7, .34, .34, 1);
const cat = new T.Group(); cat.position.set(-3.6, 4 * L, 1.75); scene.add(cat); const fur = '#3a0a20';
add(ball, fur, 0, .62, 0, 1.12, .64, .66, cat); const head = new T.Group(); head.position.set(.95, .92, .2); cat.add(head); add(ball, fur, 0, 0, 0, .5, .44, .44, head);
for (const x of [-.26, .26]) { const e = add(new T.ConeGeometry(.17, .36, 4), fur, x, .42, 0, 1, 1, 1, head); e.rotation.z = -x * .9; add(cube, '#ffd36e', x * .72, .03, .43, .15, .035, .03, head); } add(ball, '#ff9db8', 0, -.07, .45, .05, .04, .04, head);
const tail = new T.Group(); tail.position.set(-.95, .3, .2); cat.add(tail); add(new T.TorusGeometry(.62, .13, 10, 24, 2.6), fur, 0, .1, .35, 1, 1, 1, tail).rotation.x = Math.PI / 2;

// Outside: ground, clouds, stars, moon ------------------------------------
const hill = add(new T.SphereGeometry(1, 160, 90), '#e4577a', 0, -24.35, -6, 60, 24, 30); hill.castShadow = false;
const cloudTex = paint(512, 256, (g) => { g.fillStyle = '#fff4ec'; g.beginPath(); for (const [x, y, r] of [[120, 170, 62], [205, 120, 88], [310, 135, 76], [400, 178, 54]]) { g.moveTo(x + r, y); g.arc(x, y, r, 0, 7); } g.rect(120, 150, 280, 82); g.fill(); });
const clouds = []; for (let i = 0; i < 15; i++) { const m = new T.Sprite(new T.SpriteMaterial({ map: cloudTex, transparent: true, depthWrite: false, fog: false })), s = mix(5, 12, rnd()), side = i % 2 ? 1 : -1; m.position.set(side * mix(8, 20, rnd()), 4 + i * 3.1, mix(-26, -9, rnd())); m.scale.set(s, s / 2, 1); m.userData.x = m.position.x; m.userData.v = mix(.1, .3, rnd()); scene.add(m); clouds.push(m); }
const sp = new Float32Array(900 * 3); for (let i = 0; i < 900; i++) { sp[i * 3] = (rnd() - .5) * 300; sp[i * 3 + 1] = 40 + rnd() * 330; sp[i * 3 + 2] = -60 - rnd() * 90; }
const stars = new T.Points(new T.BufferGeometry().setAttribute('position', new T.BufferAttribute(sp, 3)), new T.PointsMaterial({ color: '#fff0d8', size: 2.4, sizeAttenuation: false, transparent: true, fog: false })); scene.add(stars);

// Camera: one stop for every section --------------------------------------
const STOPS = [
  { y: 5.6, H: 15.4, sky: '#ff9db8', to: '#ffd0c4' }, { y: 6.2, H: 14.6, sky: '#ffab9b', to: '#ffdcb8' }, { y: 2 * L + 2.7, H: 12.4, sky: '#ffc46b', to: '#ffe6b0' },
  { y: 3 * L + 2.7, H: 12.4, sky: '#ff9c86', to: '#ffcfa6' }, { y: 4 * L + 2.7, H: 12.4, sky: '#f58fab', to: '#ffc3b4' }, { y: 8 * L + 2, H: 27, look: 13, sky: '#210a2b', to: '#6a2752', night: 1 },
];
const stops = STOPS.map((s) => ({ ...s, a: col(s.sky), b: col(s.to) })), secs = [...document.querySelectorAll('[data-stop]')];
let vw, vh, phone, now = performance.now(), at = 0, px = 0, py = 0, mx = 0, my = 0, busy = 1;
const size = () => { vw = innerWidth; vh = canvas.clientHeight; phone = vw <= 860; gl.setPixelRatio(Math.min(devicePixelRatio, phone ? 1.75 : 2)); gl.setSize(vw, vh, false); cam.aspect = vw / vh; };
const place = () => { const mid = innerHeight / 2; const c = secs.map((s) => { const r = s.getBoundingClientRect(); return phone ? r.top : r.top + r.height / 2 - mid; }); let i = 0; while (i < c.length - 2 && c[i + 1] < 0) i++; const t = phone ? clamp(1 - c[i + 1] / innerHeight) : clamp(-c[i] / (c[i + 1] - c[i])); return i + clamp((t - .12) / .76); };
const A = col('#000'), B = col('#000'), root = document.documentElement;
function frame() {
  const i = Math.min(Math.floor(at), stops.length - 2), t = ease(clamp(at - i)), a = stops[i], b = stops[i + 1], g = (k) => mix(a[k] || 0, b[k] || 0, t), y = g('y'), look = g('look'), night = g('night');
  let H = g('H'); H = phone ? Math.max(25, 13.6 / cam.aspect) : Math.max(H, 25.4 / cam.aspect); if (phone) H = mix(H, Math.max(H, 26 / cam.aspect), night);
  const dist = H / 2 / Math.tan(cam.fov * Math.PI / 360);
  cam.position.set(px * 4.5, y + 1.4 + py * 2 - look * .3, dist * mix(1, .72, night)); cam.lookAt(0, y + look, 0);
  const cx = phone ? .5 : mix(.715, .69, night), cyy = phone ? mix(.295, .36, night) : .5; cam.setViewOffset(vw, vh, (.5 - cx) * vw, (.5 - cyy) * vh, vw, vh);
  sun.position.set(-7, y + 11, 21); sun.target.position.set(0, y + 1, 0); sun.intensity = mix(2.5, .9, night); hemi.intensity = mix(2.1, 1.7, night); hemi.color.set(night > .5 ? '#ffd9c8' : '#fff3ea');
  scene.fog.near = mix(300, dist * .9, night); scene.fog.far = mix(600, dist + 120, night); scene.fog.color.set('#210a2b');
  stars.material.opacity = clamp(night * 1.6 - .5); clouds.forEach((m) => { m.material.opacity = mix(.42, .08, night); m.position.x = m.userData.x + Math.sin(now / 9000 * m.userData.v * 4 + m.userData.x) * 1.6; });
  A.copy(a.a).lerp(b.a, t); B.copy(a.b).lerp(b.b, t); const sa = '#' + A.getHexString(), sb = '#' + B.getHexString(); root.style.setProperty('--sky', sa); root.style.background = 'linear-gradient(' + sa + ',' + sb + ') fixed';
  gl.render(scene, cam);
}
// Opening: the room empties through the hatch
let started = still; if (still) document.body.classList.add('open');
const open = () => { started = true; document.body.classList.add('open'); const n = cram.length; flying.forEach((f, i) => { if (!f.from) { moving.push({ t0: now + 1900 + (i - n) * 40, dur: 500, step: (t) => put(i, f.to.p, f.to.s, f.to.r, ease(t)) }); return; } const to = f.to || { p: V(-3 + i % 5, 2 * L + 1, -2.5), s: f.from.s, r: 0, gone: 1 }, curve = route(f.from.p, to.p); moving.push({ t0: now + i * 46, dur: 1500 + (i % 7) * 60, step: (t) => { const e = ease(t); put(i, curve.getPoint(e), f.from.s.clone().lerp(to.s, e), mix(f.from.r, to.r, e) + Math.sin(t * Math.PI) * .8, to.gone ? 1 - clamp(t * 3 - 2) : 1, Math.sin(t * Math.PI * 2) * .25); } }); }); };
let last = 0; const born = performance.now();
function tick(time) {
  requestAnimationFrame(tick); now = time; if (document.hidden) return;
  if (!started && time - born > 1100) open();
  const goalAt = place(); at += (goalAt - at) * (still ? 1 : .13); px += (mx - px) * .06; py += (my - py) * .06;
  if (moving.length) { moving = moving.filter((m) => { const t = (time - m.t0) / m.dur; if (t < 0) return true; m.step(clamp(t)); if (t >= 1) m.after?.(); return t < 1; }); const f = moving.length && started && !still ? clamp(1 - (time - born - 1100) / 3600) : 0; if (Math.abs(f - lastFull) > .04 || (f === 0 && lastFull)) { lastFull = f; drawGauge(f); } }
  if (Math.abs(at - 3) < 1.2) price.forEach((s, k) => { const aim = k < want ? 1 : 0; if (shown[k] !== aim) { shown[k] += clamp(aim - shown[k], -.12, .12); if (Math.abs(aim - shown[k]) < .02) shown[k] = aim; put(P0 + k, s.p, s.s, s.r, shown[k]); } });
  if (!still) { second.rotation.z = -time / 500; minute.rotation.z = -time / 6000; coin.rotation.y = time / 500; coin.position.y = 3 * L + 2.85 + Math.sin(time / 500) * .18; tail.rotation.y = Math.sin(time / 700) * .35; head.rotation.z = Math.sin(time / 1900) * .07; }
  const resting = !moving.length && Math.abs(goalAt - at) < .001; if (resting && time - last < 30) return; last = time; frame();
}
price.forEach((s, k) => put(P0 + k, s.p, s.s, 0, 0));
addEventListener('resize', () => { size(); }); if (!still && matchMedia('(hover:hover)').matches) addEventListener('pointermove', (e) => { mx = e.clientX / vw - .5; my = .5 - e.clientY / vh; });
size(); at = place(); requestAnimationFrame(tick);
window.__house = { jump: () => { at = place(); } };
}
}
