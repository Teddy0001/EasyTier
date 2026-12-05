#!/usr/bin/env python3
"""RFC 5389 STUN 服务器（正确实现 CHANGE-REQUEST），供 nat-lab 离线判型。

用法: python3 stun-server.py <ip1> <port1> <ip2> <port2>

两个 socket 分别绑定 (ip1,port1) 与 (ip2,port2)。
- 普通 Binding Request → 从收到请求的 socket 回 XOR-MAPPED-ADDRESS，
  CHANGED-ADDRESS 填另一个 socket 的地址。
- 带 CHANGE-REQUEST(change-ip / change-port) → 从**另一个 socket** 回包，
  EasyTier 用 recv_from_addr 与请求地址是否不同来判 filtering。

判型要求 EasyTier 侧配 >=2 个不同 STUN 服务器地址，因此
两个 socket 的 (ip,port) 都应作为 --stun-servers 传入。
"""
import select
import socket
import struct
import sys

MAGIC = 0x2112A442
BINDING_REQUEST = 0x0001
BINDING_RESPONSE = 0x0101
ATTR_XOR_MAPPED = 0x0020
ATTR_CHANGE_REQUEST = 0x0003
ATTR_SOURCE_ADDRESS = 0x0004
ATTR_CHANGED_ADDRESS = 0x0005


def xor_addr(ip: bytes, port: int) -> bytes:
    xport = port ^ (MAGIC >> 16)
    xip = bytes(a ^ b for a, b in zip(ip, struct.pack("!I", MAGIC)))
    return struct.pack("!BBH", 0, 0x01, xport) + xip


def parse_change_request(data: bytes):
    off = 20
    while off + 4 <= len(data):
        atype, alen = struct.unpack("!HH", data[off:off + 4])
        val = data[off + 4: off + 4 + alen]
        if atype == ATTR_CHANGE_REQUEST and len(val) >= 4:
            flags = struct.unpack("!I", val[:4])[0]
            return bool(flags & 0x04), bool(flags & 0x02)
        off += 4 + alen + ((-alen) % 4)
    return False, False


def addr_attr(atype: int, ip: str, port: int) -> bytes:
    v = struct.pack("!BBH", 0, 0x01, port) + socket.inet_aton(ip)
    return struct.pack("!HH", atype, len(v)) + v


def build(mapped, tid, src_ip, src_port, changed_ip, changed_port):
    attrs = b""
    xv = xor_addr(socket.inet_aton(mapped[0]), mapped[1])
    attrs += struct.pack("!HH", ATTR_XOR_MAPPED, len(xv)) + xv
    attrs += addr_attr(ATTR_SOURCE_ADDRESS, src_ip, src_port)
    attrs += addr_attr(ATTR_CHANGED_ADDRESS, changed_ip, changed_port)
    return struct.pack("!HHI", BINDING_RESPONSE, len(attrs), MAGIC) + tid + attrs


def main():
    ip1 = sys.argv[1] if len(sys.argv) > 1 else "0.0.0.0"
    port1 = int(sys.argv[2]) if len(sys.argv) > 2 else 3478
    ip2 = sys.argv[3] if len(sys.argv) > 3 else ip1
    port2 = int(sys.argv[4]) if len(sys.argv) > 4 else port1 + 1

    def mk(ip, port):
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind((ip, port))
        return s

    s1, s2 = mk(ip1, port1), mk(ip2, port2)
    socks = {s1: (ip1, port1), s2: (ip2, port2)}
    print(f"[stun] {ip1}:{port1} + {ip2}:{port2}", flush=True)

    while True:
        r, _, _ = select.select(list(socks), [], [], 1.0)
        for s in r:
            try:
                data, peer = s.recvfrom(2048)
            except Exception:
                continue
            if len(data) < 20:
                continue
            mtype, _l, magic = struct.unpack("!HHI", data[:8])
            if mtype != BINDING_REQUEST or magic != MAGIC:
                continue
            tid = data[8:20]
            chg_ip, chg_port = parse_change_request(data)
            cur_ip, cur_port = socks[s]
            other_ip, other_port = (ip2, port2) if s is s1 else (ip1, port1)
            if chg_ip or chg_port:
                out = s2 if s is s1 else s1
                sip = other_ip if chg_ip else cur_ip
                sport = other_port if chg_port else cur_port
            else:
                out, sip, sport = s, cur_ip, cur_port
            resp = build(peer, tid, sip, sport, other_ip, other_port)
            out.sendto(resp, peer)


if __name__ == "__main__":
    main()
