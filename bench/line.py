# Stands between the drive and the test server, and does what the file "mode" says:
# ok: pass everything on. dead: no answer to anything. nolog: refuse log objects only. slowlog: let them wait. eat: pass on the next log object, lose the reply, then dead.
# late: every upload takes a second, and one connection in ten gets stuck for 40.
# With a folder as fourth argument it keeps a copy of all that is not content, for logs.py.
import http.client, http.server, os, random, socketserver, sys, time
port, to, mode, keep = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3], (sys.argv + [""])[4]
class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def pass_on(self):
        t0 = time.time()
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        m = open(mode).read().strip()
        log = self.command == "PUT" and "/log/" in self.path
        if m == "slowlog" and log: time.sleep(60)
        if m == "late" and self.command == "PUT" and "/seg/" in self.path: time.sleep(40 if random.random() < .1 else 1)
        if m == "dead" or m in ("nolog", "slowlog") and log: self.close_connection = True; return
        t1 = time.time()
        c = http.client.HTTPConnection("127.0.0.1", to, timeout=60)
        c.request(self.command, self.path, body, dict(self.headers)); r = c.getresponse(); data = r.read()
        if self.command == "PUT": print(f"{t0 - T:.1f} {t1 - T:.1f} {time.time() - T:.1f} {len(body) >> 10} {self.path}", flush=True)
        if self.command == "PUT" and r.status < 300 and keep and "/seg/" not in self.path:
            open(f"{keep}/{time.time() - T:06.1f}-{port}-{self.path.split('/', 2)[2].replace('/', '-')}", "wb").write(body)
        if m == "eat" and log:
            open(mode, "w").write("dead"); print("lost the reply to", self.path, r.status, flush=True); self.close_connection = True; return
        self.send_response(r.status)
        for k, v in r.getheaders():
            if k.lower() not in ("content-length", "transfer-encoding", "connection", "date", "server"): self.send_header(k, v)
        self.send_header("content-length", r.getheader("content-length") if self.command == "HEAD" else str(len(data)))
        self.end_headers()
        if self.command != "HEAD": self.wfile.write(data)
    do_GET = do_PUT = do_HEAD = do_DELETE = do_POST = pass_on
class S(socketserver.ThreadingMixIn, http.server.HTTPServer): daemon_threads = True; request_queue_size = 128
T = time.time()
S(("127.0.0.1", port), H).serve_forever()
