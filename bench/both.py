"""The work of both.sh. Usage: both.py <folder> <rounds> <steps> <seed>"""
import hashlib, os, random, shutil, stat, subprocess, sys, threading, time

W, ROUNDS, STEPS, SEED = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
BIN = os.environ["ATTIC_BIN"]
SIZES = [0, 5, 3000, 60_000, 400_000, 1_048_576, 3_300_000]
NAMES = ["one", "two"]
LONG = 180 if "NORMAL" in os.environ else 60  # with the everyday limits a computer that was alone looks only once a minute
bad = []


def fail(why):
    print("FAILED:", why, flush=True)
    for n in NAMES:
        print(f"--- {n}", subprocess.run(["tail", "-8", f"{W}/{n}.log"], capture_output=True, text=True).stdout)
    sys.exit(1)


class Computer:
    def __init__(self, n):
        self.n, self.name, self.root, self.cache = n, NAMES[n], f"{W}/{NAMES[n]}", f"{W}/cache{n}"

    def mode(self, m):
        open(f"{W}/mode{self.n + 1}", "w").write(m)

    def up(self):
        env = [f"ATTIC_NAME={self.name}"] + ["ATTIC_SMALL=1"] * ("NORMAL" not in os.environ)
        log = open(f"{W}/{self.name}.log", "ab")
        self.p = subprocess.Popen(["sudo", *env, BIN, "mount", f"http://127.0.0.1:913{self.n + 1}/bucket", self.root, self.cache, "64"], stdout=log, stderr=log)
        for _ in range(300):
            if os.path.ismount(self.root):
                return
            if self.p.poll() is not None:
                break
            time.sleep(0.1)
        fail(f"{self.name} did not mount")

    def down(self):
        subprocess.run(["sudo", "umount", self.root])
        try:
            self.p.wait(60)
        except subprocess.TimeoutExpired:
            fail(f"{self.name} did not stop")

    def kill(self):
        time.sleep(1)  # by then the journal has what was closed
        subprocess.run(["sudo", "pkill", "-9", "-f", f"^{BIN} mount .* {self.root} "])
        self.p.wait()
        subprocess.run(["sudo", "umount", "-l", self.root])
        # As if it had been making new files in the place of these when it was killed.
        subprocess.run(["sudo", "sh", "-c", f'cd {self.cache}/f && for f in *; do [ -e "$f" ] && echo half > "$f.new"; done; true'])

    def sync(self):
        return subprocess.run(["sudo", "timeout", "60", BIN, "sync", self.cache], capture_output=True, text=True).stdout


def tags(p):
    return {n: os.getxattr(p, n) for n in sorted(os.listxattr(p))}


def view(root):
    """path -> type, mode, time, which names are one file, the content, and the tags"""
    out, same, seen = {}, {}, {}
    def trouble(x):
        if isinstance(x, FileNotFoundError):
            raise x  # see same()
        bad.append(str(x))

    for d, ds, fs in os.walk(root, onerror=trouble):
        ds.sort()
        for n in ds + sorted(fs):
            p = os.path.join(d, n)
            r = os.path.relpath(p, root)
            s = os.lstat(p)
            if s.st_size and not stat.S_ISDIR(s.st_mode):
                try:
                    os.readlink(p) if stat.S_ISLNK(s.st_mode) else open(p, "rb").read()
                except FileNotFoundError:
                    raise
                except OSError as x:
                    fail(f"{time.strftime('%T')} cannot read {p}, #{s.st_ino - 1}, {s.st_size} bytes: {x}")
            if stat.S_ISLNK(s.st_mode):
                out[r] = ("link", os.readlink(p))
            elif stat.S_ISDIR(s.st_mode):
                out[r] = ("dir", s.st_mode, tags(p))
            else:
                if s.st_ino not in seen:
                    seen[s.st_ino] = hashlib.md5(open(p, "rb").read()).hexdigest() if s.st_size else ""
                out[r] = ("file", s.st_mode, s.st_size, s.st_mtime_ns, s.st_nlink, same.setdefault(s.st_ino, r), seen[s.st_ino], tags(p))
    return out


def content(v):
    return {x[6]: k for k, x in v.items() if x[0] == "file" and x[2]}


def work(c, seed, steps, held):
    """Random changes. Both computers use the same few names, so that they get in each other's way."""
    rnd = random.Random(seed)
    own = {}

    def folder():
        d = c.root
        while rnd.random() < 0.6:
            d = os.path.join(d, f"d{rnd.randrange(4)}")
        return d if os.path.isdir(d) else c.root

    def path():
        d = folder()
        if rnd.random() < 0.7:
            try:
                fs = [n for n in os.listdir(d) if not n.startswith("only") and os.path.isfile(os.path.join(d, n))]
                if fs:
                    return os.path.join(d, rnd.choice(fs))
            except OSError:
                pass
        return os.path.join(d, f"f{rnd.randrange(12)}.txt")

    mine = f"{c.root}/only-{c.name}"
    os.makedirs(mine, exist_ok=True)
    for i in range(steps):
        op = rnd.choices(["write", "part", "append", "cut", "delete", "move", "mkdir", "movedir", "rmtree", "hard", "chmod", "save", "link", "own", "hold", "read", "tag"],
                         [16, 16, 8, 5, 8, 12, 8, 5, 2, 5, 4, 10, 2, 8, 3, 8, 8])[0]
        try:
            if op == "write":
                open(path(), "wb").write(rnd.randbytes(rnd.choice(SIZES)))
            elif op == "part":
                p = path()
                with open(p, "r+b") as f:
                    f.seek(rnd.randrange(os.path.getsize(p) + 1))
                    f.write(rnd.randbytes(rnd.choice([7, 5000, 700_000])))
            elif op == "append":
                p = path()
                if os.path.exists(p):
                    open(p, "ab").write(rnd.randbytes(rnd.choice([9, 9000])))
            elif op == "cut":
                p = path()
                os.truncate(p, rnd.randrange(os.path.getsize(p) + 1))
            elif op == "delete":
                os.unlink(path())
            elif op == "move":
                os.rename(path(), path() if rnd.random() < 0.5 else os.path.join(folder(), f"m{rnd.randrange(12)}.txt"))
            elif op == "mkdir":
                os.mkdir(os.path.join(folder(), f"d{rnd.randrange(4)}"))
            elif op == "movedir":
                a, b = folder(), os.path.join(folder(), f"d{rnd.randrange(4)}")
                if a != c.root:
                    os.rename(a, b)
            elif op == "rmtree":
                d = folder()
                if d != c.root:
                    shutil.rmtree(d)
            elif op == "hard":
                os.link(path(), os.path.join(folder(), f"h{rnd.randrange(12)}.txt"))
            elif op == "chmod":
                os.chmod(path(), rnd.choice([0o600, 0o644, 0o755]))
            elif op == "save":
                p = path()
                t = p + f".tmp{c.n}"
                open(t, "wb").write(rnd.randbytes(rnd.choice(SIZES)))
                os.replace(t, p)
            elif op == "link":
                os.symlink("somewhere", os.path.join(folder(), f"s{rnd.randrange(5)}"))
            elif op == "own":
                n, data = f"{mine}/f{rnd.randrange(9)}", rnd.randbytes(rnd.choice(SIZES))
                open(n, "wb").write(data)
                os.setxattr(n, "user.own", hashlib.md5(data).hexdigest().encode() if data else b"")
                own[os.path.basename(n)] = hashlib.md5(data).hexdigest() if data else ""
            elif op == "hold" and held is not None:
                held.append(os.open(path(), os.O_RDWR))
            elif op == "read":
                open(path(), "rb").read()
            elif op == "tag":
                p = path() if rnd.random() < 0.8 else folder()
                n = f"user.t{rnd.randrange(3)}"
                if rnd.random() < 0.3:
                    os.removexattr(p, n)
                else:
                    os.setxattr(p, n, rnd.randbytes(rnd.choice([0, 9, 3000])))
        except OSError as x:
            if x.errno in (5, 11, 28, 35, 116, 117) or x.errno == 22 and op != "movedir":
                bad.append(f"{c.name}: {op}: {x}")
        time.sleep(rnd.choice([0, 0, 0, 0.02]))
    c.own.update(own)


def same(cs, when):
    """Waits until both show the same."""
    t = time.time()
    while True:
        said = [c.sync() for c in cs]
        time.sleep(1.2)
        try:
            a, b = view(cs[0].root), view(cs[1].root)
        except FileNotFoundError as x:
            if time.time() - t > LONG:
                fail(f"{when}: a file is listed but not there: {x}")
            continue  # a change from the other one arrived during the look
        if a == b:
            return a, time.time() - t
        if time.time() - t > LONG:
            diff = [(k, a.get(k), b.get(k)) for k in sorted(set(a) | set(b)) if a.get(k) != b.get(k)]
            fail(f"{when}: {len(diff)} of {len(a)} differ: {diff[:6]}\n{said}\n{bad[-3:]}")


cs = [Computer(0), Computer(1)]
for c in cs:
    c.own = {}
    c.up()
rnd = random.Random(SEED)
same(cs, "at the start")
for by in cs[::-1]:
    # A folder that changes after a program opened it and before the program reads it.
    late = os.scandir(cs[0].root)
    open(f"{by.root}/late-{by.name}", "w").close()
    for _ in range(LONG * 5):
        if os.path.exists(f"{cs[0].root}/late-{by.name}"):
            break
        by.sync()
        time.sleep(0.2)
    os.stat(cs[0].root)
    list(late)
    late.close()
    time.sleep(0.2)
    if f"late-{by.name}" not in os.listdir(cs[0].root):
        fail(f"a file that {by.name} made while a folder was open is not listed")
# Files that are deleted while a program has them open, here or by the other one, can be read and written until they are closed.
# The other one made them, because each cleans up only behind itself.
kept = {}
for who in cs:
    for by in cs:
        for size in (5000, 3_300_000):
            n, data = f"kept-{who.n}{by.n}-{size}", rnd.randbytes(size)
            open(f"{cs[1 - who.n].root}/{n}", "wb").write(data)
            kept[n] = who, by, data
same(cs, "with files to keep open")
fds = {n: os.open(f"{who.root}/{n}", os.O_RDWR) for n, (who, _, _) in kept.items()}
[os.unlink(f"{by.root}/{n}") for n, (_, by, _) in kept.items()]
for k in range(12):
    # Something to do, so that both clean up behind the deleted files.
    [open(f"{c.root}/busy-{c.n}", "wb").write(rnd.randbytes(700_000)) for c in cs]
    [c.sync() for c in cs]
    time.sleep(1)
for n, (who, by, data) in kept.items():
    os.posix_fadvise(fds[n], 0, 0, os.POSIX_FADV_DONTNEED)
    try:
        if os.pread(fds[n], len(data), 0) != data:
            fail(f"{n} was deleted by {by.name} while {who.name} had it open, and reads wrong")
        os.pwrite(fds[n], b"more", 100)
        os.fsync(fds[n])
        if os.pread(fds[n], 4, 100) != b"more":
            fail(f"{n} was deleted by {by.name} while {who.name} had it open, and cannot be changed")
    except OSError as x:
        fail(f"{n} was deleted by {by.name} while {who.name} had it open: {x}")
    os.close(fds[n])
same(cs, "after deleted files were closed")
# One moves large files that the other one writes anew or deletes, with a program still in some of them. They stay, whole, in one of
# the versions from before they were deleted, and everyone has the same one: also who hears of it all at once, and who starts anew.
for by, at_once in ((cs[0], False), (cs[1], False), (cs[0], True), (cs[1], True)):
    to, files = cs[1 - by.n], {}
    for size in (1 << 20, 3_300_000):
        for how in ("open", "closed", "after"):
            n, data = f"moved-{to.n}-{size}-{how}-{at_once:d}", rnd.randbytes(size)
            files[n] = [data]
            open(f"{by.root}/{n}", "wb").write(data)
    same(cs, "with files to move")
    [c.mode("nolog") for c in cs]
    if at_once:
        by.mode("dead")
    fds = {}
    for n, was in files.items():
        os.rename(f"{by.root}/{n}", f"{by.root}/{n}-away")
        fds[n] = os.open(f"{to.root}/{n}", os.O_RDWR)
        if not n.endswith(f"after-{at_once:d}"):
            was.append(rnd.randbytes(len(was[0])))
            os.pwrite(fds[n], was[1], 0)
            os.fsync(fds[n])
        if "closed" in n:
            os.close(fds.pop(n))
    if at_once:
        to.mode("ok")
        to.sync()
    time.sleep(3)  # for the content to be sent
    [os.unlink(f"{to.root}/{n}") for n in files]
    for n, fd in fds.items():
        if "after" in n:
            os.pwrite(fd, rnd.randbytes(len(files[n][0])), 0)
            os.fsync(fd)
    to.mode("ok")
    to.sync()
    time.sleep(2)
    to.sync()
    by.mode("ok")
    when = f"after files moved by {by.name} were deleted by {to.name}" + ", all at once" * at_once
    first, _ = same(cs, when)
    for n, was in files.items():
        if open(f"{to.root}/{n}-away", "rb").read() not in was:
            fail(f"{when}: {n} is neither of the versions there were")
    [os.close(fd) for fd in fds.values()]
    for c in cs:
        same(cs, f"{when}, closed")
        c.down()
        subprocess.run(["sudo", "rm", "-rf", c.cache])
        c.up()
        if same(cs, f"{when}, {c.name} with an empty cache")[0] != first:
            fail(f"{when}: {c.name} with an empty cache shows something else")
# A folder that is deleted here with a program still in it, and comes back because the other one put a file there.
os.mkdir(f"{cs[0].root}/back")
same(cs, "with a new folder")
[c.mode("nolog") for c in cs]
inside = os.open(f"{cs[0].root}/back", os.O_RDONLY)
os.rmdir(f"{cs[0].root}/back")
open(f"{cs[1].root}/back/file", "w").close()
time.sleep(1)
[c.mode("ok") for c in cs]
now, _ = same(cs, "after a folder came back")
os.close(inside)
if "back/file" not in now:
    fail("the folder that came back is empty")
# Both put tags on the same files without hearing of each other, and do other things to them: no tag gets lost.
for i in range(3):
    open(f"{cs[0].root}/tagged-{i}", "wb").write(b"before")
os.mkdir(f"{cs[0].root}/tagged-d")
same(cs, "with files to tag")
[c.mode("nolog") for c in cs]
for c in cs:
    for n in ("0", "1", "2", "d"):
        os.setxattr(f"{c.root}/tagged-{n}", f"user.{c.name}", c.name.encode())
        os.setxattr(f"{c.root}/tagged-{n}", "user.both", c.name.encode())
    os.mkdir(f"{c.root}/tagged-new")
    os.setxattr(f"{c.root}/tagged-new", f"user.{c.name}", b"x")
open(f"{cs[0].root}/tagged-1", "wb").write(b"after")
os.rename(f"{cs[1].root}/tagged-2", f"{cs[1].root}/tagged-3")
time.sleep(1)
[c.mode("ok") for c in cs]
now, _ = same(cs, "after both put tags on the same files")
for n in ("0", "1", "3", "d", "new"):
    t = now[f"tagged-{n}"][-1]
    if not {"user.one", "user.two"} <= set(t) or n != "new" and t["user.both"] not in (b"one", b"two"):
        fail(f"tagged-{n} lost a tag: {t}")
if open(f"{cs[1].root}/tagged-1", "rb").read() != b"after" or any("(from" in k for k in now if k.startswith("tagged")):
    fail("a tag got in the way of the content")
conflicts = 0
for r in range(ROUNDS):
    kind = ["apart", "apart", "together", "apart and killed", "reply lost", "new computer"][r % 6]
    if kind != "together":
        # Content goes out, but nobody hears of any change.
        [c.mode("nolog") for c in cs]
    before, held = now, [[], []] if r % 2 else [None, None]
    ts = [threading.Thread(target=work, args=(c, f"{SEED}-{r}-{c.n}", STEPS, held[c.n])) for c in cs]
    [t.start() for t in ts]
    [t.join() for t in ts]
    if kind != "together":
        time.sleep(rnd.choice([0, 2, 5]))
        views = [view(c.root) for c in cs]
        if kind == "apart and killed":
            [os.close(fd) for h in held if h for fd in h]
            held = [None, None]
            for c in cs:
                c.kill()
                c.up()
        if kind == "reply lost":
            cs[r // 6 % 2].mode("eat")
            time.sleep(3)
        if rnd.random() < 0.3:
            # One of them is sent whole before the other one hears of anything.
            cs[0].mode("ok")
            cs[0].sync()
    [c.mode("ok") for c in cs]
    if kind == "apart" and r % 4 == 1:
        time.sleep(rnd.random() * 3)
        c = cs[rnd.randrange(2)]
        [os.close(fd) for fd in held[c.n] or []]
        held[c.n] = None
        c.kill()
        c.up()
    if any(held):
        now, _ = same(cs, f"round {r}, {kind}, files open")
        for c in cs:
            for fd in held[c.n] or []:
                os.pwrite(fd, b"late %d %d" % (r, c.n), 3)
                os.close(fd)
    now, took = same(cs, f"round {r}, {kind}")
    if bad:
        fail(f"round {r}, {kind}: {bad[:5]}")
    if kind != "together" and not any(held):
        old, end = content(before), content(now)
        for c, v in zip(cs, views):
            lost = [(k, h) for h, k in content(v).items() if h not in old and h not in end]
            if lost:
                fail(f"round {r}, {kind}: {len(lost)} files that {c.name} wrote are lost: {lost[:6]}")
        lost = [k for h, k in old.items() if all(h in content(v) for v in views) and h not in end]
        if lost:
            fail(f"round {r}, {kind}: {len(lost)} files that nobody touched are lost: {lost[:6]}")
    for c in cs:
        for n, h in c.own.items():
            if now.get(f"only-{c.name}/{n}", [None] * 7)[6] != h:
                fail(f"round {r}, {kind}: {c.name}'s own file {n} is not as it was written")
            if now[f"only-{c.name}/{n}"][7].get("user.own") != h.encode():
                fail(f"round {r}, {kind}: {c.name}'s own file {n} lost its tag")
    if kind == "new computer":
        cs[1].down()
        subprocess.run(["sudo", "rm", "-rf", cs[1].cache])
        cs[1].up()
        after, _ = same(cs, f"round {r}, with an empty cache")
        if after != now:
            fail(f"round {r}: a computer with an empty cache shows something else")
    copies = sum("(from " in k for k in now)
    conflicts += copies
    print(f"round {r}, {kind}: same after {took:.0f} s, {len(now)} items, {copies} of them kept beside another version", flush=True)
    # Not too many files, so that they keep meeting.
    if len(now) > 150:
        for n in os.listdir(cs[0].root):
            p = os.path.join(cs[0].root, n)
            if n.startswith("d"):
                shutil.rmtree(p, ignore_errors=True)
            elif os.path.isfile(p):
                os.unlink(p)
        now, _ = same(cs, f"round {r}, emptied")
for c in cs:
    c.down()
for n in NAMES:
    out = subprocess.run(f"grep -iE 'panic|error|cannot|could not|WRONG' {W}/{n}.log | sort | uniq -c | sort -rn | head -8; tail -1 {W}/{n}.log", shell=True, capture_output=True, text=True).stdout
    print(f"--- {n}\n{out}")
print(f"{conflicts} times both versions were kept\nPASSED" if not bad else f"FAILED {bad[:5]}")
sys.exit(bool(bad))
