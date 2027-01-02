"""Does the same random file operations on a drive and on a plain folder, and compares them.
Usage: torture.py <drive folder> <plain folder> <seed> <operations> [compare]"""
import filecmp, mmap, os, random, shutil, stat, sys

drive, plain, seed, count = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
rnd = random.Random(seed)
SIZES = [0, 1, 100, 4096, 70_000, 400_000, 524_288, 524_289, 1_048_576, 1_500_000, 5_000_000]


def tags(p):
    return {n: os.getxattr(p, n) for n in sorted(os.listxattr(p)) if n.startswith("user.")}


def tree(root):
    out, same = {}, {}
    for d, dirs, files in os.walk(root):
        dirs.sort()
        for n in dirs + sorted(files):
            p = os.path.join(d, n)
            s = os.lstat(p)
            r = os.path.relpath(p, root)
            if stat.S_ISLNK(s.st_mode):
                out[r] = ("link", os.readlink(p))
            elif stat.S_ISDIR(s.st_mode):
                out[r] = ("dir", s.st_mode, tags(p))
            else:
                # Which names belong to one file: each says the first name that was seen for it.
                out[r] = ("file", s.st_mode, s.st_size, s.st_nlink, same.setdefault(s.st_ino, r), tags(p))
    return out


def compare(when):
    a, b = tree(drive), tree(plain)
    if a != b:
        diff = [(k, a.get(k), b.get(k)) for k in sorted(set(a) | set(b)) if a.get(k) != b.get(k)]
        sys.exit(f"DIFFERENT {when}: {len(diff)} items, first {diff[:5]}")
    for k, v in b.items():
        if v[0] == "file" and not filecmp.cmp(os.path.join(drive, k), os.path.join(plain, k), shallow=False):
            x, y = open(os.path.join(drive, k), "rb").read(), open(os.path.join(plain, k), "rb").read()
            at = next((i for i in range(min(len(x), len(y))) if x[i] != y[i]), -1)
            sys.exit(f"DIFFERENT {when}: content of {k} at byte {at} of {len(y)}")
    return len(b)


def content(n):
    return rnd.randbytes(n) if rnd.random() < 0.5 else (b"some words %d " % rnd.randrange(1000) * (n // 10 + 1))[:n]


if len(sys.argv) > 5:
    print("same:", compare("after restart"), "items")
    sys.exit()

files, dirs, links = [], [""], []
for d, ds, fs in os.walk(plain):
    r = os.path.relpath(d, plain)
    r = "" if r == "." else r
    dirs += [os.path.join(r, x) for x in ds]
    files += [os.path.join(r, x) for x in fs if not os.path.islink(os.path.join(d, x))]
logs = []
kept = []  # files held open on both sides


def both(f):
    res = []
    for root in (drive, plain):
        try:
            res.append((True, f(root)))
        except OSError as x:
            res.append((False, x.errno))
    if res[0] != res[1]:
        sys.exit(f"DIFFERENT result at {f.__qualname__}: {str(res[0])[:90]} and {str(res[1])[:90]}")
    return res[0]


def pwrite(p, off, data, how):
    def f(root):
        fd = os.open(os.path.join(root, p), os.O_RDWR | (os.O_CREAT if how == "create" else 0), 0o644)
        try:
            os.pwrite(fd, data, off)
            if how == "sync":
                os.fsync(fd)
            if how == "read":
                return os.pread(fd, 100_000, max(0, off - 50_000))
        finally:
            os.close(fd)
    return f


for i in range(count):
    op = rnd.choices(["new", "write", "append", "cut", "delete", "move", "mkdir", "rmtree", "link", "save", "chmod", "map", "hold", "copy", "swap", "read", "log", "hard", "tag"],
                     [20, 20, 12, 8, 8, 8, 4, 0.5, 2, 8, 3, 4, 4, 4, 2, 10, 6, 9, 9])[0]
    f = rnd.choice(files) if files else None
    if op == "new" or not f:
        p = os.path.join(rnd.choice(dirs), f"f{seed}-{i}")
        data = content(rnd.choice(SIZES))
        if both(lambda r: open(os.path.join(r, p), "wb").write(data))[0]:
            files.append(p)
    elif op == "write":
        size = os.path.getsize(os.path.join(plain, f))
        off = rnd.randrange(size + 1) if rnd.random() < 0.9 else size + rnd.randrange(3_000_000)
        both(pwrite(f, off, content(rnd.choice([1, 500, 4096, 60_000, 1_200_000])), rnd.choice(["", "sync", "read"])))
    elif op == "append":
        data = [content(rnd.choice([10, 5000, 100_000])) for _ in range(rnd.randrange(1, 6))]
        def app(r):
            with open(os.path.join(r, f), "ab", buffering=0) as h:
                for x in data:
                    h.write(x)
        both(app)
    elif op == "cut":
        n = rnd.choice([0, 1, 300_000, 524_288, 1_048_576, 2_000_000, rnd.randrange(6_000_000)])
        both(lambda r: os.truncate(os.path.join(r, f), n))
    elif op == "delete":
        both(lambda r: os.unlink(os.path.join(r, f)))
        files.remove(f)
    elif op == "move":
        to = os.path.join(rnd.choice(dirs), f"m{seed}-{i}") if rnd.random() < 0.6 else rnd.choice(files)
        if both(lambda r: os.rename(os.path.join(r, f), os.path.join(r, to)))[0] and to != f:
            files.remove(f)
            if to not in files:
                files.append(to)
    elif op == "mkdir":
        p = os.path.join(rnd.choice(dirs), f"d{seed}-{i}")
        both(lambda r: os.mkdir(os.path.join(r, p)))
        dirs.append(p)
    elif op == "rmtree" and len(dirs) > 3:
        p = rnd.choice(dirs[1:])
        both(lambda r: shutil.rmtree(os.path.join(r, p)))
        gone = lambda x: x == p or x.startswith(p + "/")
        files, dirs = [x for x in files if not gone(x)], [x for x in dirs if not gone(x)]
    elif op == "link":
        p = os.path.join(rnd.choice(dirs), f"l{seed}-{i}")
        both(lambda r: os.symlink(f, os.path.join(r, p)))
    elif op == "hard":  # one more name for the same file
        p = os.path.join(rnd.choice(dirs) if rnd.random() < 0.7 else os.path.dirname(f), f"h{seed}-{i}")
        if both(lambda r: os.link(os.path.join(r, f), os.path.join(r, p)))[0]:
            files.append(p)
            both(lambda r: os.stat(os.path.join(r, f)).st_nlink)
    elif op == "save":  # as editors do it: a new file, renamed over the old one
        data = content(rnd.choice(SIZES[:8]))
        def save(r):
            t = os.path.join(r, f) + ".tmp"
            with open(t, "wb") as h:
                h.write(data)
                if rnd.random() < 0:
                    os.fsync(h.fileno())
            os.replace(t, os.path.join(r, f))
        both(save)
    elif op == "tag":  # what belongs to a file or folder beside its content
        p, n, data = rnd.choice([f, f, rnd.choice(dirs)]), f"user.t{rnd.randrange(4)}", content(rnd.choice([0, 1, 20, 3000]))
        if rnd.random() < 0.3:
            both(lambda r: os.removexattr(os.path.join(r, p), n))
        else:
            how = rnd.choice([0, 0, 0, os.XATTR_CREATE, os.XATTR_REPLACE])
            both(lambda r: os.setxattr(os.path.join(r, p), n, data, how))
        both(lambda r: tags(os.path.join(r, p)))
    elif op == "chmod":
        m = rnd.choice([0o600, 0o644, 0o755])
        both(lambda r: os.chmod(os.path.join(r, f), m))
        both(lambda r: os.utime(os.path.join(r, f), ns=(1, 1_700_000_000_123_456_789)) or os.stat(os.path.join(r, f)).st_mtime_ns)
    elif op == "map" and os.path.getsize(os.path.join(plain, f)) > 0:
        size = os.path.getsize(os.path.join(plain, f))
        at, data = rnd.randrange(size), content(3000)
        def mapped(r):
            with open(os.path.join(r, f), "r+b") as h, mmap.mmap(h.fileno(), 0) as m:
                x = data[:size - at]
                m[at:at + len(x)] = x
                m.flush()
        both(mapped)
    elif op == "hold":  # keep it open, perhaps delete it, and use it later
        if len(kept) > 5:
            pair = kept.pop(rnd.randrange(len(kept)))
            x = [os.pread(fd, 8_000_000, 0) for fd in pair]
            if x[0] != x[1]:
                sys.exit(f"DIFFERENT content of a file held open, step {i}")
            [os.pwrite(fd, b"late", 5) for fd in pair]
            [os.close(fd) for fd in pair]
        else:
            kept.append([os.open(os.path.join(r, f), os.O_RDWR) for r in (drive, plain)])
    elif op == "copy":
        p = os.path.join(rnd.choice(dirs), f"c{seed}-{i}")
        both(lambda r: shutil.copy2(os.path.join(r, f), os.path.join(r, p)) and None)
        files.append(p)
    elif op == "swap":
        d = rnd.choice(dirs)
        both(lambda r: sorted(os.listdir(os.path.join(r, d))))
    elif op == "log":  # small files that stay open and grow while their neighbours are sent
        if len(logs) > 4:
            for fd in logs.pop(0):
                os.close(fd)
        p = os.path.join(rnd.choice(dirs), f"g{seed}-{i}")
        logs.append([os.open(os.path.join(r, p), os.O_RDWR | os.O_CREAT) for r in (drive, plain)])
        files.append(p)
        for pair in logs:
            data = content(rnd.choice([30, 3000, 60_000]))
            for fd in pair:
                os.pwrite(fd, data, os.fstat(fd).st_size)
    elif op == "read":
        off = rnd.randrange(3_000_000)
        def rd(r):
            with open(os.path.join(r, f), "rb") as h:
                h.seek(off)
                return h.read(200_000)
        both(rd)
    if i % 400 == 399:
        compare(f"after step {i}")
for pair in kept + logs:
    [os.close(fd) for fd in pair]
print("same:", compare("at the end"), "items")
