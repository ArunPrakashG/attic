#!/bin/bash
# Many programs open, half read and close folders for a minute while files in them come and go. Usage: folders.sh
HERE=$(cd "$(dirname "$0")/.." && pwd); BIN=${ATTIC_BIN:-$HERE/target/release/attic}
. "$(dirname "$0")/place.sh"
W=$B/folders; PORT=9129
stop() { sudo umount $W/m 2>/dev/null; sleep 1; sudo umount -l $W/m 2>/dev/null; pkill -f "^rclone serve s3 --addr 127.0.0.1:$PORT .*$W/s3"; }
stop; sudo rm -rf $W; mkdir -p $W/{m,s3/bucket}
tmux new-session -d -s attic-folders-s3 "rclone serve s3 --addr 127.0.0.1:$PORT --vfs-cache-mode off $W/s3"; sleep 1
tmux new-session -d -s attic-folders "sudo $BIN mount http://127.0.0.1:$PORT/bucket $W/m $W/cache 64 > $W/log 2>&1"
for k in $(seq 100); do mountpoint -q $W/m && break; sleep .1; done
python3 -I - $W/m <<'E'
import multiprocessing, os, random, sys, time
r=sys.argv[1]; end=time.time()+60; n=[0,0]; bad=[]
for i in range(4):
    os.mkdir(f"{r}/d{i}"); [open(f"{r}/d{i}/s{j}","w").close() for j in range(300)]
def look():
    x=random.Random()
    while time.time()<end and not bad:
        try:
            with os.scandir(f"{r}/d{x.randrange(4)}") as s:
                c=0
                for e in s:
                    c+=1
                    if x.random()<.002: break
                else:
                    if c<300: bad.append(f"only {c} files")
            n[0]+=1
        except OSError as e: bad.append(str(e))
def change(k):
    x=random.Random()
    while time.time()<end and not bad:
        p=f"{r}/d{x.randrange(4)}/t{k}-{x.randrange(50)}"
        try:
            open(p,"w").close() if x.random()<.5 else os.path.exists(p) and os.unlink(p)
            n[1]+=1
        except OSError as e: bad.append(str(e))
mp=multiprocessing.get_context("fork")
def run(f,*a):
    f(*a)
    if bad: print("FAILED:", bad, flush=True)
    sys.exit(bool(bad))
ps=[mp.Process(target=run,args=(look,)) for _ in range(12)]+[mp.Process(target=run,args=(change,k)) for k in range(3)]
[p.start() for p in ps]; [p.join() for p in ps]
sys.exit(any(p.exitcode for p in ps))
E
r=$?; mountpoint -q $W/m || { echo "FAILED: the drive is gone"; r=1; }
[ $r = 0 ] && echo PASSED || tail -5 $W/log
stop; exit $r
