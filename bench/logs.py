"""Shows what log objects (or parts of the listing) say. Usage: logs.py [-w word] <file>...
With -w only the lines that have this word in them, for example a name or #<file number> or b<block number>."""
import struct, sys
from compression import zstd

WORDS = {1: 4, 2: 1, 3: 4, 4: 5, 5: 2, 6: 5, 7: 1, 8: 1, 9: 1, 10: 0, 11: 0, 12: 0, 13: 4, 14: 3, 15: 0, 16: 9, 17: 5, 18: 2, 19: 8, 20: 2, 21: 1, 22: 4, 23: 2}
args = sys.argv[1:]
word = args.pop(1) if args[0] == "-w" else None
for path in args[word is not None:]:
    d, p, out = zstd.decompress(open(path, "rb").read()[16:]), 0, []
    while p < len(d):
        tag = d[p]
        w = struct.unpack_from(f"<{WORDS[tag]}I", d, p + 1)
        p += 1 + 4 * WORDS[tag]
        if tag == 1:
            size, mtime, mode, n = struct.unpack_from("<QqHH", d, p)
            name = d[p + 20:p + 20 + n].decode(errors="replace")
            p += 20 + n
            out.append(f"#{w[0]} {name} in #{w[1]} first b{w[2]} aux {w[3]} size {size} time {mtime} mode {mode:o}")
        elif tag == 14:
            p += w[2]
            out.append(f"data b{w[0]} at {w[1]} {w[2]} bytes")
        elif tag == 23:
            out.append(f"tags of #{w[0]}: {d[p:p + w[1]]!r}")
            p += w[1]
        else:
            out.append({2: "dead #{0}", 3: "run of b{0}: {1} on is b{2} on, {3} blocks", 4: "place b{0} : seg {1} at {2}, {3} of {4}", 5: "seg {0} size {1}", 6: "count: log {2} seg {3} next b{4}",
                        7: "dirty b{0}", 8: "here b{0}", 9: "gone b{0}", 10: "cut", 11: "sent", 12: "sync", 15: "saved", 17: "part {0} from {1} in {3:x}{2:08x}, {4} items", 18: "upto {0}",
                        20: "did #{0} {1}", 21: "theirs {0}"}.get(tag, f"tag {tag} " + " ".join(map(str, w))).format(*w))
    lines = [x for x in out if not word or word in x.split()]
    if lines:
        print(f"== {path.split('/')[-1]}")
        print("\n".join("  " + x for x in lines))
