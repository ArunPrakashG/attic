// The parts of the page that work without the 3D house.
const $ = (id) => document.getElementById(id);
const FILES = [
  { id: 'pdf', name: 'invoice.pdf', about: 'One small file', s: 0.12, say: 'Open in 0.12 seconds.' },
  { id: 'mp4', name: 'holiday.mp4', about: 'Video, 512 MB', s: 0.21, say: 'The start of the video arrives in 0.21 seconds. The rest follows while you watch.' },
  { id: 'src', name: 'project', about: 'Folder, 1,000 small files', s: 1.5, say: 'All 1,000 files read in 1.5 seconds.' },
  { id: 'zip', name: 'archive.zip', about: 'All 512 MB of it', s: 26.5, say: 'This one really takes 26.5 seconds on a 158 Mbps line. We sped up the box.' },
];
const KEEP = 2, here = [], hooks = {};
$('files').innerHTML = FILES.map((f) => `<li><button type="button" id="f-${f.id}"><b>${f.name}</b><i>${f.about}</i><span>In the cloud</span></button></li>`).join('');
for (const f of FILES) {
  const b = $('f-' + f.id), tag = b.querySelector('span');
  b.onclick = () => {
    if (here.includes(f)) { $('say').textContent = f.name + ' is already on your PC, so it opens at once.'; return; }
    here.push(f); b.classList.add('here'); tag.textContent = f.s + ' s';
    let words = f.say;
    if (here.length > KEEP) {
      const old = here.shift(), o = $('f-' + old.id);
      o.classList.remove('here'); o.querySelector('span').textContent = 'In the cloud';
      words += ' ' + old.name + ' made room for it. This demo keeps two files on the PC; you choose how much Attic keeps on yours.';
      hooks.up?.(old.id);
    }
    $('say').textContent = words; hooks.down?.(f.id);
    const top = $('shelf').getBoundingClientRect().top; // on a phone, keep the house in view above the list
    if (innerWidth <= 860 && top < innerHeight * .46) scrollBy({ top: top - innerHeight * .5 });
  };
}

const bar = (who, s, max, us) => `<div class="bar${us ? ' us' : ''}"><span>${who}</span><u style="--w:${(s / max).toFixed(4)}">${s} s</u></div>`;
$('race').innerHTML = [
  ['10,000 small files, many at once', 1.8, 8.0], ['1,000 small files, one by one', 1.5, 1.4],
  ['Copying a code project with git', 0.4, 0.6], ['A whole 512 MB file', 26.5, 4.1],
].map(([job, a, h]) => `<div><strong>${job}</strong>${bar('Attic', a, Math.max(a, h), 1)}${bar('Hard disk', h, Math.max(a, h))}</div>`).join('');
$('rivals').innerHTML = [['Attic', 1.5, 1], ['ZeroFS', 2.5], ['JuiceFS', 95], ['geesefs', 98], ['rclone', 106]].map(([n, s, us]) => bar(n, s, 106, us)).join('');

const size = (v) => { const g = 10 * Math.pow(400, v / 100); return g < 100 ? Math.round(g / 5) * 5 : g < 1000 ? Math.round(g / 10) * 10 : Math.round(g / 100) * 100; };
function cost() {
  const gb = size(+$('gb').value);
  const usd = Math.max(0, gb - 10) * 0.0185, drive = +$('drive').value || 0;
  $('gbOut').textContent = gb >= 1000 ? (gb / 1000).toFixed(1).replace('.0', '') + ' TB' : gb + ' GB';
  $('gb').setAttribute('aria-valuetext', $('gbOut').textContent);
  $('usd').textContent = usd ? '$' + usd.toFixed(2) : 'Free';
  $('price').lastChild.textContent = usd ? ' a month' : ' at this size';
  const m = usd ? drive / usd : Infinity;
  $('months').textContent = !drive ? '' : m === Infinity ? 'You’d never spend that here.' : m >= 24 ? 'That pays for ' + (m / 12 >= 10 ? Math.round(m / 12) : (m / 12).toFixed(1).replace('.0', '')) + ' years here.'
    : m >= 12 ? 'That pays for ' + Math.round(m) + ' months here.' : 'That pays for only ' + Math.max(1, Math.round(m)) + (Math.round(m) <= 1 ? ' month' : ' months') + ' here. If you need this much for long, buy the drive.';
  hooks.fill?.(gb);
}
$('gb').value = 50; $('gb').oninput = $('drive').oninput = cost; cost();
