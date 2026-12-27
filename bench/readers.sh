#!/bin/bash
# Files grow while other programs look at them: a size must never go back, and the bytes must be right. Usage: readers.sh [seconds]
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}; T=${1:-40}
. "$(dirname "$0")/place.sh"
W=$B/readers; PORT=9173; U=http://127.0.0.1:$PORT/bucket; M=$W/mnt
nos3() { pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; }
end() { sudo umount -l $M 2>/dev/null; nos3; exit $1; }
sudo umount -l $M 2>/dev/null; nos3; sudo rm -rf --one-file-system $W; mkdir -p $W/{mnt,s3/bucket}
tmux new-session -d -s attic-s3r "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3 > $W/s3.log 2>&1"; sleep 1
tmux new-session -d -s attic-readers "sudo ATTIC_SMALL=1 $BIN mount $U $M $W/cache 512 2>&1 | tee -a $W/log"; for i in $(seq 100); do mountpoint -q $M && break; sleep .1; done
python3 - $M $T <<'E' || { echo FAILED; tail -5 $W/log; end 1; }
import multiprocessing as mp, os, random, sys, time
mp.set_start_method("fork")
m, until = sys.argv[1], time.time() + int(sys.argv[2])
def chunk(f, i): return random.Random(f * 1000003 + i).randbytes(16) * 1024  # 16 KB
def write(f):
    r = 0
    while time.time() < until:
        p = f"{m}/w{f}-{r}"
        with open(p + ".part", "wb", buffering=0) as o:
            for i in range(random.randrange(20, 1500)):
                o.write(chunk(f, i))
                if i % 7 == 0: time.sleep(.0005)
        want = (i + 1) << 14
        os.rename(p + ".part", p)
        got = os.stat(p).st_size
        assert got == want, f"{p}: {got} bytes after closing, not {want}"
        data = open(p, "rb").read()
        assert len(data) == want and all(data[k << 14:(k + 1) << 14] == chunk(f, k) for k in range(0, i + 1, 5)), f"{p}: read {len(data)} of {want}"
        if r > 2: os.unlink(f"{m}/w{f}-{r - 3}")
        r += 1
def look(f, seed):
    rnd, last, name, n = random.Random(seed), 0, "", 0
    while time.time() < until:
        try: names = [x for x in os.listdir(m) if x.startswith(f"w{f}-") and x.endswith(".part")]
        except FileNotFoundError: continue
        if not names: continue
        try:
            fd = os.open(f"{m}/{names[0]}", os.O_RDONLY)
        except FileNotFoundError: continue
        if names[0] != name: name, last = names[0], 0
        s = os.fstat(fd).st_size
        # While a write is on its way, the kernel can answer with the size before it. Only for a moment.
        for _ in range(100):
            if s >= last: break
            time.sleep(.005); s = os.fstat(fd).st_size
        assert s >= last, f"{name} went from {last} back to {s} bytes"
        last = s
        if s >= 1 << 14:
            i = rnd.choice([0, (s >> 14) - 1, rnd.randrange(s >> 14)])
            # The size can be seen a moment before the bytes that go with it, but what is read must be right.
            want = chunk(f, i)
            for _ in range(100):
                got = os.pread(fd, 1 << 14, i << 14)
                assert want.startswith(got), f"{name}: wrong bytes in chunk {i} of {s >> 14}"
                if got == want: break
                time.sleep(.005)
            assert got == want, f"{name}: chunk {i} of {s >> 14} stays short, {len(got)} bytes"
            n += 1
        os.close(fd)
def guard(fn, *a):
    try: fn(*a)
    except AssertionError as x: print(x, flush=True); os._exit(1)
ps = [mp.Process(target=guard, args=(write, f)) for f in range(4)] + [mp.Process(target=guard, args=(look, f, s)) for f in range(4) for s in range(2)]
[p.start() for p in ps]; [p.join() for p in ps]
sys.exit(any(p.exitcode for p in ps))
E
sudo $BIN sync $W/cache | tail -2; echo PASSED; end 0
