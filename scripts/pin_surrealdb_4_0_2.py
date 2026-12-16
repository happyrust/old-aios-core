#!/usr/bin/env python3
"""把 Cargo.lock 中的 SurrealDB 依赖族钉到官方 4.0.2 发布时的解析结果。

背景（2026-12-16 复现）：crates.io 上 `surrealdb 4.0.2` 对 30 余个子 crate
（surrealdb-core / -types / -rpc / -engine-* …）用的是 `^4.0.2` 插入符约束，
而官方已发布 4.1.0。仅在 Cargo.toml 写 `surrealdb = "=4.0.2"` 时，新解析会得到
「SDK 4.0.2 + 子 crate 4.1.0」的混搭，`surrealdb` 本身在 `engine/remote/ws`
编译失败（11 个 E0277/E0308）。因此必须由锁文件把整族钉在 4.0.2。

用法：
  python3 scripts/pin_surrealdb_4_0_2.py [--manifest-path <Cargo.toml>] [--check]

  --check  只校验，不修改；不满足时退出码 1（可用于构建前检查）。

钉死规则（与 4.0.2 发布当期的解析一致，见 gen-model-surreal4 旧锁文件）：
  - 所有名称以 `surrealdb` 开头、版本为 4.x 的包 -> 4.0.2
  - surrealdb-protocol -> 0.14.1
  - surrealdb-diskann  -> 0.61.0
  - 4.0.2 不存在的新子 crate（如 4.1.0 新增的 surrealdb-cbor）在父包降级后应自动消失
  - 锁文件中不得出现其它 surrealdb 主版本（例如 2.x fork）
"""
import argparse
import re
import subprocess
import sys
from pathlib import Path

TARGET_MAIN = "4.0.2"
EXTRA_TARGETS = {"surrealdb-protocol": "0.14.1", "surrealdb-diskann": "0.61.0"}


def lock_packages(lock: Path):
    text = lock.read_text()
    pkgs = []
    for block in text.split("[[package]]")[1:]:
        name = re.search(r'^name = "([^"]+)"', block, re.M)
        ver = re.search(r'^version = "([^"]+)"', block, re.M)
        src = re.search(r'^source = "([^"]+)"', block, re.M)
        if name and ver:
            pkgs.append((name.group(1), ver.group(1), src.group(1) if src else ""))
    return pkgs


def wanted(name: str, ver: str):
    if not name.startswith("surrealdb"):
        return None
    if name in EXTRA_TARGETS:
        return EXTRA_TARGETS[name]
    if ver.split(".")[0] == "4":
        return TARGET_MAIN
    return None


def problems(pkgs):
    bad = []
    for name, ver, _src in pkgs:
        if not name.startswith("surrealdb"):
            continue
        if name in ("surrealdb", "surrealdb-core") and ver.split(".")[0] != "4":
            bad.append((name, ver, "非 4.x 主版本（依赖图只允许一个 surrealdb 主版本）"))
            continue
        if name == "surrealdb-cbor":
            bad.append((name, ver, "4.0.2 不含此 crate，说明仍有 4.1.x 子包残留"))
            continue
        w = wanted(name, ver)
        if w is not None and ver != w:
            bad.append((name, ver, f"应为 {w}"))
    return bad


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--manifest-path", default="Cargo.toml")
    ap.add_argument("--check", action="store_true")
    args = ap.parse_args()
    manifest = Path(args.manifest_path).resolve()
    lock = manifest.parent / "Cargo.lock"
    if not lock.exists():
        if args.check:
            print(f"[pin-surrealdb] 缺少 {lock}", file=sys.stderr)
            return 1
        subprocess.run(["cargo", "generate-lockfile", "--manifest-path", str(manifest)], check=True)

    for _round in range(12):
        bad = problems(lock_packages(lock))
        if not bad:
            break
        if args.check:
            for b in bad:
                print(f"[pin-surrealdb] {b[0]} {b[1]}: {b[2]}", file=sys.stderr)
            return 1
        progressed = False
        for name, ver, _ in bad:
            if name == "surrealdb-cbor":
                continue
            target = EXTRA_TARGETS.get(name, TARGET_MAIN)
            cmd = ["cargo", "update", "--manifest-path", str(manifest), "-p", f"{name}@{ver}", "--precise", target]
            r = subprocess.run(cmd, capture_output=True, text=True)
            if r.returncode == 0:
                progressed = True
                print(f"[pin-surrealdb] {name} {ver} -> {target}")
            else:
                tail = r.stderr.strip().splitlines()[-1] if r.stderr.strip() else str(r.returncode)
                print(f"[pin-surrealdb] 本轮暂未能钉 {name} {ver}: {tail}")
        if not progressed:
            break

    pkgs = lock_packages(lock)
    bad = problems(pkgs)
    print("[pin-surrealdb] 锁文件中的 surrealdb 依赖族：")
    for n, v in sorted({(n, v) for n, v, _ in pkgs if n.startswith("surrealdb")}):
        print(f"  {n} {v}")
    if bad:
        for b in bad:
            print(f"[pin-surrealdb] 未满足：{b[0]} {b[1]}: {b[2]}", file=sys.stderr)
        return 1
    print("[pin-surrealdb] OK：整族为 4.0.2 发布期解析，且只有一个 surrealdb 主版本")
    return 0


if __name__ == "__main__":
    sys.exit(main())
