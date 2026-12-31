#!/usr/bin/env python3
"""校验 e2e 中 backup-mail 插件发出的 .eml（由 scripts/mock-smtp.py 落盘）。

用法：check-backup-eml.py <msg.eml> [--expect <zip 条目名>]...

断言：是 multipart/mixed；有附件头；附件 base64 解码后是合法 zip，
且包含 db/blog.db 与 program/resources/...（有 --expect 时也逐一要求）。
"""
import base64
import io
import re
import sys
import zipfile


def main():
    if len(sys.argv) < 2:
        print("usage: check-backup-eml.py <msg.eml> [--expect <entry>]...")
        return 2
    path = sys.argv[1]
    expect = []
    args = sys.argv[2:]
    while args:
        a = args.pop(0)
        if a == "--expect" and args:
            expect.append(args.pop(0))
    raw = open(path, "rb").read()
    if b"Content-Type: multipart/mixed" not in raw:
        print("FAIL: 不是 multipart/mixed")
        return 1
    m = re.search(rb'Content-Disposition: attachment; filename="([^"]+)"', raw)
    if not m:
        print("FAIL: 没有附件头 Content-Disposition")
        return 1
    name = m.group(1).decode()
    head_end = raw.find(b"\r\n\r\n", m.start())
    if head_end < 0:
        print("FAIL: 附件头不完整")
        return 1
    body_start = head_end + 4
    nxt = raw.find(b"\r\n--", body_start)
    if nxt < 0:
        print("FAIL: 附件缺少结束 boundary")
        return 1
    b64 = re.sub(rb"\s+", b"", raw[body_start:nxt])
    try:
        data = base64.b64decode(b64)
        z = zipfile.ZipFile(io.BytesIO(data))
    except Exception as e:
        print("FAIL: 附件不是合法 zip：%s" % e)
        return 1
    names = z.namelist()
    for n in ["db/blog.db"] + expect:
        if n not in names:
            print("FAIL: zip 缺少条目 %s（共 %d 项，前 10 项：%s）" % (n, len(names), names[:10]))
            return 1
    if not any(n.startswith("program/resources/") for n in names):
        print("FAIL: zip 缺少 program/resources/（前 10 项：%s）" % (names[:10],))
        return 1
    print("OK %s entries=%d bytes=%d" % (name, len(names), len(data)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
