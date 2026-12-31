#!/usr/bin/env python3
"""极简 SMTP 收信桩（仅 e2e 测试用，不用于生产）。

用法：python3 scripts/mock-smtp.py <port> <out_dir>

监听 127.0.0.1:<port>，把每封 DATA 阶段收到的邮件原始字节写入
<out_dir>/msg-1.eml、msg-2.eml …（不校验认证、不真正投递）。
支持 EHLO / HELO / MAIL FROM / RCPT TO / DATA / RSET / NOOP / QUIT。
"""
import os
import socket
import sys
import threading

LOCK = threading.Lock()
COUNTER = [0]


def handle(conn, out_dir):
    try:
        f = conn.makefile("rb")
        conn.sendall(b"220 mock-smtp ready\r\n")
        while True:
            line = f.readline()
            if not line:
                break
            up = line.strip().upper()
            if up.startswith(b"EHLO") or up.startswith(b"HELO"):
                conn.sendall(b"250-mock-smtp\r\n250 SIZE 104857600\r\n")
            elif up.startswith(b"MAIL FROM") or up.startswith(b"RCPT TO"):
                conn.sendall(b"250 OK\r\n")
            elif up == b"DATA":
                conn.sendall(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                chunks = []
                while True:
                    l = f.readline()
                    if not l:
                        break
                    if l in (b".\r\n", b".\n"):
                        break
                    if l.startswith(b".."):
                        l = l[1:]  # dot-unstuffing
                    chunks.append(l)
                data = b"".join(chunks)
                with LOCK:
                    COUNTER[0] += 1
                    n = COUNTER[0]
                with open(os.path.join(out_dir, "msg-%d.eml" % n), "wb") as fp:
                    fp.write(data)
                conn.sendall(b"250 OK queued\r\n")
            elif up in (b"RSET", b"NOOP"):
                conn.sendall(b"250 OK\r\n")
            elif up == b"QUIT":
                conn.sendall(b"221 Bye\r\n")
                break
            else:
                conn.sendall(b"250 OK\r\n")
    except Exception:
        pass
    finally:
        try:
            conn.close()
        except Exception:
            pass


def main():
    if len(sys.argv) < 3:
        print("usage: mock-smtp.py <port> <out_dir>", file=sys.stderr)
        sys.exit(2)
    port = int(sys.argv[1])
    out_dir = sys.argv[2]
    os.makedirs(out_dir, exist_ok=True)
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(32)
    while True:
        conn, _ = srv.accept()
        threading.Thread(target=handle, args=(conn, out_dir), daemon=True).start()


if __name__ == "__main__":
    main()
