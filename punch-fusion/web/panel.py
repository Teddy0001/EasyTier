#!/usr/bin/env python3
"""EasyTier 本机 Web 控制面板（punch-fusion）

单文件、零第三方依赖（仅 Python 标准库），面向“浏览器替代桌面 App/安卓 App”：
- 管理本机 easytier-core 进程（启动/停止/重启），含打洞强度 --punch-intensity
- 所有状态经由 `easytier-cli -o json` 读取，覆盖 peer/route/port-forward/…
- 内嵌单文件前端 index.html

用法:
    python3 panel.py --core /path/easytier-core --cli /path/easytier-cli \
        --bind 127.0.0.1 --port 8899

环境变量:
    PANEL_BIND / PANEL_PORT / ET_CORE / ET_CLI / ET_RPC_PORTAL / ET_LOG
"""
import argparse
import json
import os
import shlex
import signal
import subprocess
import sys
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))

DEFAULTS = {
    "network_name": "et-panel",
    "network_secret": "et-panel-secret",
    "peer": "tcp://183.230.36.171:11010",
    "ipv4": "10.99.0.10",
    "no_tun": True,
    "punch_intensity": "balanced",
    # 方案 B（低延迟 + 高带宽）预设：主通道 QUIC、KCP 兜底、多跳选最低延迟。
    "enable_quic_proxy": True,
    "enable_kcp_proxy": True,
    "latency_first": True,
    "enable_udp_fec": False,
}

# 布尔型开关 -> core 的 CLI 长参，值以 "true"/"false" 显式传递。
BOOL_FLAGS = {
    "no_tun": "--no-tun",
    "enable_quic_proxy": "--enable-quic-proxy",
    "enable_kcp_proxy": "--enable-kcp-proxy",
    "latency_first": "--latency-first",
    "enable_udp_fec": "--enable-udp-fec",
}


class CoreManager:
    """Supervises one easytier-core process."""

    def __init__(self, core_bin, cli_bin, rpc_portal, log_path):
        self.core_bin = core_bin
        self.cli_bin = cli_bin
        self.rpc_portal = rpc_portal
        self.log_path = log_path
        self.proc = None
        self.lock = threading.Lock()
        self.cfg = dict(DEFAULTS)

    # ---- lifecycle ----
    def _cmd(self):
        c = self.cfg
        args = [
            self.core_bin,
            "--rpc-portal", self.rpc_portal,
            "--network-name", str(c["network_name"]),
            "--network-secret", str(c["network_secret"]),
            "--punch-intensity", str(c["punch_intensity"]),
        ]
        if c.get("ipv4"):
            args += ["--ipv4", str(c["ipv4"])]
        if c.get("peer"):
            args += ["--peers", str(c["peer"])]
        for key, flag in BOOL_FLAGS.items():
            val = c.get(key, DEFAULTS.get(key))
            args += [flag, "true" if val else "false"]
        return args

    def status(self):
        with self.lock:
            running = self.proc is not None and self.proc.poll() is None
            return {
                "running": running,
                "pid": self.proc.pid if running else None,
                "config": self.cfg,
                "argv": self._cmd(),
                "rpc_portal": self.rpc_portal,
            }

    def start(self):
        with self.lock:
            if self.proc is not None and self.proc.poll() is None:
                return {"ok": True, "msg": "already running"}
            logf = open(self.log_path, "ab", buffering=0)
            self.proc = subprocess.Popen(
                self._cmd(), stdout=logf, stderr=logf,
                stdin=subprocess.DEVNULL, start_new_session=True,
            )
            return {"ok": True, "pid": self.proc.pid}

    def stop(self):
        with self.lock:
            if self.proc is None or self.proc.poll() is not None:
                return {"ok": True, "msg": "not running"}
            try:
                os.killpg(os.getpgid(self.proc.pid), signal.SIGTERM)
            except Exception:
                self.proc.terminate()
            try:
                self.proc.wait(timeout=8)
            except Exception:
                try:
                    os.killpg(os.getpgid(self.proc.pid), signal.SIGKILL)
                except Exception:
                    self.proc.kill()
            return {"ok": True}

    def restart(self):
        self.stop()
        time.sleep(1)
        return self.start()

    # ---- data ----
    def cli(self, args):
        cmd = [self.cli_bin, "--rpc-portal", self.rpc_portal, "-o", "json"] + list(args)
        try:
            out = subprocess.run(cmd, capture_output=True, timeout=10)
        except Exception as e:
            return {"ok": False, "error": str(e)}
        if out.returncode != 0:
            return {"ok": False, "error": out.stderr.decode("utf-8", "replace")[:2000]}
        try:
            return {"ok": True, "data": json.loads(out.stdout.decode("utf-8", "replace") or "null")}
        except Exception:
            return {"ok": True, "data": out.stdout.decode("utf-8", "replace")}

    def logs(self, n=200):
        try:
            with open(self.log_path, "rb") as f:
                data = f.read()
            lines = data.decode("utf-8", "replace").splitlines()
            return "\n".join(lines[-n:])
        except Exception as e:
            return f"(no log: {e})"


class Handler(BaseHTTPRequestHandler):
    mgr: CoreManager = None  # set in main
    server_version = "punch-panel"

    def log_message(self, *a):
        pass

    def _send(self, code, body, ctype="application/json; charset=utf-8"):
        if isinstance(body, (dict, list)):
            body = json.dumps(body, ensure_ascii=False).encode("utf-8")
        elif isinstance(body, str):
            body = body.encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def _read_json(self):
        n = int(self.headers.get("Content-Length", 0) or 0)
        if n <= 0:
            return {}
        try:
            return json.loads(self.rfile.read(n).decode("utf-8"))
        except Exception:
            return {}

    def do_GET(self):
        u = urllib.parse.urlparse(self.path)
        q = urllib.parse.parse_qs(u.query)
        p = u.path
        if p in ("/", "/index.html"):
            try:
                with open(os.path.join(HERE, "index.html"), "rb") as f:
                    return self._send(200, f.read(), "text/html; charset=utf-8")
            except Exception as e:
                return self._send(500, f"panel index.html missing: {e}", "text/plain")
        if p == "/api/status":
            return self._send(200, self.mgr.status())
        if p == "/favicon.ico":
            return self._send(204, b"")
        if p == "/api/logs":
            return self._send(200, self.mgr.logs(int(q.get("n", ["200"])[0])))
        if p == "/api/cli":
            sub = q.get("cmd", [])
            if isinstance(sub, str):
                sub = [sub]
            return self._send(200, self.mgr.cli(sub))
        return self._send(404, {"error": "not found"})

    def do_POST(self):
        u = urllib.parse.urlparse(self.path)
        if u.path == "/api/config":
            body = self._read_json()
            for k in DEFAULTS:
                if k in body:
                    self.mgr.cfg[k] = body[k]
            return self._send(200, {"ok": True, "config": self.mgr.cfg})
        if u.path == "/api/control":
            action = (self._read_json() or {}).get("action", "")
            fn = {"start": self.mgr.start, "stop": self.mgr.stop,
                  "restart": self.mgr.restart}.get(action)
            if not fn:
                return self._send(400, {"ok": False, "error": f"bad action {action}"})
            return self._send(200, fn())
        return self._send(404, {"error": "not found"})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--core", default=os.environ.get("ET_CORE", "easytier-core"))
    ap.add_argument("--cli", default=os.environ.get("ET_CLI", "easytier-cli"))
    ap.add_argument("--bind", default=os.environ.get("PANEL_BIND", "127.0.0.1"))
    ap.add_argument("--port", type=int, default=int(os.environ.get("PANEL_PORT", "8899")))
    ap.add_argument("--rpc-portal", default=os.environ.get("ET_RPC_PORTAL", "127.0.0.1:15888"))
    ap.add_argument("--log", default=os.environ.get("ET_LOG", "/tmp/easytier-core-panel.log"))
    args = ap.parse_args()

    mgr = CoreManager(args.core, args.cli, args.rpc_portal, args.log)
    Handler.mgr = mgr
    srv = ThreadingHTTPServer((args.bind, args.port), Handler)
    print(f"[punch-panel] serving on http://{args.bind}:{args.port}  core={args.core}")
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
