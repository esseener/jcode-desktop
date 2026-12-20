#!/usr/bin/env python3
"""Jcode 桌面端中文词典自检与新增英文文案扫描（纯 Python 3 标准库，零外部依赖）。

检查项：
  1. crates/jcode-desktop-i18n/src/dict_*.rs 中每张词典表是否严格按 Rust &str
     字节序（UTF-8 字节）升序排列；支持 --fix-sort 自动排序。
  2. 是否存在重复 key（含跨表/跨文件重复）或空译文。
  3. crates/jcode-desktop-ui/src、jcode-desktop-accounts-ui/src、
     jcode-desktop-voice/src 中所有 tr("...") 引用的英文 key 是否已收录进词典；
     tr_or("...") 的首个参数同样扫描，但缺失时仅告警不失败（其兜底文本
     本身可直接展示）；--unused 可列出已不再被引用的词典条目，
     --strict-unused 在此基础上把未使用条目视为失败（默认不开启）。

存在排序错误、重复 key、空译文或缺失词条时返回非零退出码（可接入 CI）。
"""
from __future__ import annotations

import argparse
import pathlib
import re
import sys
from dataclasses import dataclass, field
from typing import Dict, List, Optional, Tuple

# 在 Windows 重定向输出（如 GitHub Actions）时避免 GBK/cp1252 编码错误。
for _stream in (sys.stdout, sys.stderr):
    try:
        _stream.reconfigure(encoding="utf-8", errors="replace")
    except Exception:
        pass

SCAN_DIRS = (
    "crates/jcode-desktop-ui/src",
    "crates/jcode-desktop-accounts-ui/src",
    "crates/jcode-desktop-voice/src",
)
DICT_DIR = "crates/jcode-desktop-i18n/src"

IDENT_CHARS = set("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_")
RAW_PREFIX_RE = re.compile(r'([bc]?)r(#*)"')
TABLE_HEAD_RE = re.compile(
    r'(?:\bpub(?:\s*\([^)]*\))?\s+)?\b(?:const|static)\s+'
    r'([A-Za-z_][A-Za-z0-9_]*)\s*:[^=]*?=\s*&?\s*\['
)


def _is_ident_char(ch: str) -> bool:
    return ch in IDENT_CHARS


def decode_rust_string(content: str) -> str:
    """解码 Rust 普通字符串字面量内部的转义序列。"""
    out: List[str] = []
    i = 0
    n = len(content)
    while i < n:
        ch = content[i]
        if ch != "\\":
            out.append(ch)
            i += 1
            continue
        i += 1
        if i >= n:
            out.append("\\")
            break
        esc = content[i]
        i += 1
        if esc == "n":
            out.append("\n")
        elif esc == "r":
            out.append("\r")
        elif esc == "t":
            out.append("\t")
        elif esc == "0":
            out.append("\0")
        elif esc == "\\":
            out.append("\\")
        elif esc == "'":
            out.append("'")
        elif esc == '"':
            out.append('"')
        elif esc == "x":
            hex_digits = content[i : i + 2]
            i += 2
            try:
                out.append(chr(int(hex_digits, 16)))
            except ValueError:
                out.append("?")
        elif esc == "u":
            if i < n and content[i] == "{":
                close = content.find("}", i)
                if close != -1:
                    hex_digits = content[i + 1 : close].replace("_", "")
                    i = close + 1
                    try:
                        out.append(chr(int(hex_digits, 16)))
                    except ValueError:
                        pass
        elif esc == "\n":
            while i < n and content[i] in " \t\r\n":
                i += 1
        else:
            out.append(esc)
    return "".join(out)


@dataclass
class StringToken:
    start: int
    end: int
    value: str


@dataclass
class LexResult:
    strings: List[StringToken]
    code: str  # 与原文等长，注释与字符串字面量位置被空格替换（保留换行）


def lex_rust(text: str) -> LexResult:
    """轻量 Rust 词法扫描：提取字符串字面量，并生成屏蔽注释/字符串的代码副本。"""
    n = len(text)
    code = list(text)
    strings: List[StringToken] = []

    def blank(start: int, end: int) -> None:
        for pos in range(start, min(end, n)):
            if code[pos] not in "\r\n":
                code[pos] = " "

    i = 0
    while i < n:
        ch = text[i]

        # 行注释
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            end = text.find("\n", i)
            if end == -1:
                end = n
            blank(i, end)
            i = end
            continue

        # 块注释（支持嵌套）
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            depth = 1
            j = i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth += 1
                    j += 2
                elif text.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            blank(i, j)
            i = j
            continue

        # 原始字符串：r"..."、r#"..."#、br#"..."#
        if ch in "rbc":
            prev_ok = i == 0 or not _is_ident_char(text[i - 1])
            if prev_ok:
                m = RAW_PREFIX_RE.match(text, i)
                if m:
                    hashes = m.group(2)
                    content_start = m.end()
                    end_marker = '"' + hashes
                    close = text.find(end_marker, content_start)
                    if close != -1:
                        strings.append(
                            StringToken(i, close + len(end_marker), text[content_start:close])
                        )
                        blank(i, close + len(end_marker))
                        i = close + len(end_marker)
                        continue

        # 普通字符串："..."、b"..."、c"..."
        quote_pos = -1
        literal_start = i
        if ch == '"':
            quote_pos = i
        elif ch in "bc" and i + 1 < n and text[i + 1] == '"':
            prev_ok = i == 0 or not _is_ident_char(text[i - 1])
            if prev_ok:
                quote_pos = i + 1
        if quote_pos != -1:
            j = quote_pos + 1
            while j < n:
                cj = text[j]
                if cj == "\\":
                    j += 2
                    continue
                if cj == '"':
                    break
                if cj == "\n":
                    break
                j += 1
            if j < n and text[j] == '"':
                value = decode_rust_string(text[quote_pos + 1 : j])
                strings.append(StringToken(literal_start, j + 1, value))
                blank(literal_start, j + 1)
                i = j + 1
                continue
            i = quote_pos + 1
            continue

        # 字符字面量（避开 '"' 这类字符字面量干扰）
        if ch == "'":
            m = re.match(r"'(?:\\.|[^'\\\n])'", text[i:])
            if m:
                i += m.end()
                continue
            i += 1
            continue

        i += 1

    return LexResult(strings=strings, code="".join(code))


def line_of(text: str, offset: int) -> int:
    return text.count("\n", 0, offset) + 1


@dataclass
class DictEntry:
    file: str
    table: str
    key: str
    value: str
    key_line: int
    value_line: int
    tuple_start: int
    tuple_close: int

    @property
    def key_bytes(self) -> bytes:
        return self.key.encode("utf-8")


@dataclass
class DictTable:
    name: str
    body_start: int
    body_end: int
    entries: List[DictEntry] = field(default_factory=list)


@dataclass
class DictFile:
    path: pathlib.Path
    display: str
    text: str
    has_bom: bool
    tables: List[DictTable]


def find_matching_bracket(code: str, open_pos: int) -> int:
    depth = 0
    for j in range(open_pos, len(code)):
        cj = code[j]
        if cj == "[":
            depth += 1
        elif cj == "]":
            depth -= 1
            if depth == 0:
                return j
    return -1


def parse_entries(
    text: str, code: str, strings: List[StringToken], body_start: int, body_end: int, display: str, table_name: str
) -> List[DictEntry]:
    tokens = [t for t in strings if body_start < t.start and t.end < body_end]
    entries: List[DictEntry] = []
    k = 0
    while k + 1 < len(tokens):
        a = tokens[k]
        b = tokens[k + 1]
        before = code[body_start:a.start]
        between = code[a.end:b.start]
        after = code[b.end:body_end]
        m_open = re.search(r"\(\s*$", before)
        if (
            m_open
            and re.fullmatch(r"\s*,\s*", between)
            and re.match(r"\s*\)", after)
        ):
            tuple_open = body_start + m_open.start()
            m_close = re.match(r"\s*\)", after)
            tuple_close = b.end + m_close.end()
            entries.append(
                DictEntry(
                    file=display,
                    table=table_name,
                    key=a.value,
                    value=b.value,
                    key_line=line_of(text, a.start),
                    value_line=line_of(text, b.start),
                    tuple_start=tuple_open,
                    tuple_close=tuple_close,
                )
            )
            k += 2
        else:
            k += 1
    return entries


def parse_dict_text(text: str, display: str, table_fallback: str) -> Tuple[List[DictTable], LexResult]:
    lexed = lex_rust(text)
    code = lexed.code
    tables: List[DictTable] = []
    for m in TABLE_HEAD_RE.finditer(code):
        open_pos = code.rfind("[", m.start(), m.end())
        if open_pos == -1:
            continue
        close_pos = find_matching_bracket(code, open_pos)
        if close_pos == -1:
            continue
        name = m.group(1)
        entries = parse_entries(text, code, lexed.strings, open_pos + 1, close_pos, display, name)
        tables.append(DictTable(name=name, body_start=open_pos + 1, body_end=close_pos, entries=entries))
    if not tables:
        entries = parse_entries(text, code, lexed.strings, 0, len(text), display, table_fallback)
        if entries:
            tables.append(DictTable(name=table_fallback, body_start=0, body_end=len(text), entries=entries))
    return tables, lexed


def load_dict_file(path: pathlib.Path, root: pathlib.Path) -> DictFile:
    raw = path.read_bytes()
    has_bom = raw.startswith(b"\xef\xbb\xbf")
    text = raw.decode("utf-8-sig") if has_bom else raw.decode("utf-8")
    display = path.relative_to(root).as_posix()
    tables, _ = parse_dict_text(text, display, path.stem)
    return DictFile(path=path, display=display, text=text, has_bom=has_bom, tables=tables)


def save_dict_file(df: DictFile) -> None:
    data = df.text.encode("utf-8")
    if df.has_bom:
        data = b"\xef\xbb\xbf" + data
    df.path.write_bytes(data)


def table_is_sorted(table: DictTable) -> bool:
    keys = [e.key_bytes for e in table.entries]
    return all(keys[i - 1] < keys[i] for i in range(1, len(keys)))


def describe_sort_violations(table: DictTable, limit: int = 60) -> List[str]:
    entries = table.entries
    sorted_entries = sorted(entries, key=lambda e: e.key_bytes)
    rank = {id(e): idx for idx, e in enumerate(sorted_entries)}
    reports: List[str] = []
    for idx, entry in enumerate(entries):
        target = rank[id(entry)]
        if target == idx:
            continue
        if target == 0:
            where = f'建议移到表首（第 {sorted_entries[1].key_line} 行 "{sorted_entries[1].key}" 之前）'
        elif target == len(sorted_entries) - 1:
            where = f'建议移到表尾（第 {sorted_entries[target - 1].key_line} 行 "{sorted_entries[target - 1].key}" 之后）'
        else:
            prev_e = sorted_entries[target - 1]
            next_e = sorted_entries[target + 1]
            where = (
                f'建议移到第 {prev_e.key_line} 行 "{prev_e.key}" 之后、'
                f'第 {next_e.key_line} 行 "{next_e.key}" 之前'
            )
        reports.append(
            f"{entry.file}:{entry.key_line} 表 {table.name} 排序错误："
            f'"{entry.key}"（第 {idx + 1} 条，应为第 {target + 1} 条）；{where}'
        )
    if len(reports) > limit:
        extra = len(reports) - limit
        reports = reports[:limit] + [f"... 其余 {extra} 条排序错误已省略"]
    return reports


def table_needs_sort(table: DictTable) -> bool:
    """键序列是否偏离字节序（相等 key 交给重复检查，不在此处死循环）。"""
    keys = [e.key_bytes for e in table.entries]
    return keys != sorted(keys)


def fix_dict_file_sorts(df: DictFile) -> int:
    """按 Rust &str 字节序重排文件内所有乱序的词典表，返回修复的表数量。"""
    fixed = 0
    while True:
        tables, _ = parse_dict_text(df.text, df.display, df.path.stem)
        df.tables = tables
        target_table: Optional[DictTable] = None
        for table in tables:
            if len(table.entries) >= 2 and table_needs_sort(table):
                target_table = table
                break
        if target_table is None:
            break
        entries = target_table.entries
        ordered = sorted(entries, key=lambda e: e.key_bytes)
        body_start, body_end = target_table.body_start, target_table.body_end
        prefix = df.text[body_start:entries[0].tuple_start]
        suffix = df.text[entries[-1].tuple_close:body_end]
        separators = [
            df.text[entries[i].tuple_close:entries[i + 1].tuple_start]
            for i in range(len(entries) - 1)
        ]
        cores = {id(e): df.text[e.tuple_start:e.tuple_close] for e in entries}
        pieces = [prefix, cores[id(ordered[0])]]
        for i in range(1, len(ordered)):
            pieces.append(separators[i - 1])
            pieces.append(cores[id(ordered[i])])
        pieces.append(suffix)
        df.text = df.text[:body_start] + "".join(pieces) + df.text[body_end:]
        fixed += 1
    if fixed:
        df.tables, _ = parse_dict_text(df.text, df.display, df.path.stem)
        save_dict_file(df)
    return fixed


@dataclass
class TrUsage:
    key: str
    file: str
    line: int
    func: str = "tr"  # "tr" 或 "tr_or"


def scan_tr_usage(path: pathlib.Path, root: pathlib.Path) -> List[TrUsage]:
    raw = path.read_bytes()
    text = raw.decode("utf-8-sig", errors="replace")
    lexed = lex_rust(text)
    code = lexed.code
    display = path.relative_to(root).as_posix()
    usages: List[TrUsage] = []
    for token in lexed.strings:
        before = code[max(0, token.start - 120):token.start]
        m = re.search(r"\b(tr_or|tr)(?:\s*!\s*)?\(\s*$", before)
        if not m:
            continue
        after = code[token.end:token.end + 40]
        if not re.match(r"\s*[,)]", after):
            continue
        usages.append(
            TrUsage(key=token.value, file=display, line=line_of(text, token.start), func=m.group(1))
        )
    return usages


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Jcode 桌面端中文词典自检与新增英文 tr(\"...\") 文案扫描（纯标准库，可接入 CI）"
    )
    parser.add_argument(
        "--fix-sort",
        action="store_true",
        help="自动按 Rust &str 字节序重排未排序的词典表（会原地修改 dict_*.rs）",
    )
    parser.add_argument(
        "--unused",
        action="store_true",
        help="列出词典中已不再被任何 tr(\"...\") 引用的条目",
    )
    parser.add_argument(
        "--strict-unused",
        action="store_true",
        help="把未被引用的词典条目视为失败（默认不开启，以免误杀保留词条；CI/维护者可按需启用）",
    )
    parser.add_argument(
        "--root",
        default=None,
        help="仓库根目录（默认：本脚本所在 scripts/ 目录的上一级）",
    )
    parser.add_argument(
        "--dict-dir",
        default=DICT_DIR,
        help=f"词典目录，相对仓库根目录（默认：{DICT_DIR}）",
    )
    args = parser.parse_args(argv)

    root = (
        pathlib.Path(args.root).resolve()
        if args.root
        else pathlib.Path(__file__).resolve().parent.parent
    )
    dict_dir = root / args.dict_dir

    print("==== Jcode 桌面端 i18n 词典检查 ====")
    print(f"仓库根目录：{root}")
    print(f"词典目录  ：{dict_dir}")

    # ---------- 1. 读取词典 ----------
    dict_paths = sorted(dict_dir.glob("dict_*.rs")) if dict_dir.is_dir() else []
    dict_files: List[DictFile] = []
    for path in dict_paths:
        try:
            dict_files.append(load_dict_file(path, root))
        except UnicodeDecodeError as exc:
            print(f"[错误] 无法以 UTF-8 读取 {path}: {exc}")

    if not dict_dir.is_dir():
        print(f"[警告] 未找到词典目录：{dict_dir}")
    elif not dict_paths:
        print(f"[警告] 词典目录下没有 dict_*.rs 文件：{dict_dir}")

    all_tables: List[DictTable] = [t for df in dict_files for t in df.tables]
    all_entries: List[DictEntry] = [e for t in all_tables for e in t.entries]
    dict_keys: Dict[str, List[DictEntry]] = {}
    for entry in all_entries:
        dict_keys.setdefault(entry.key, []).append(entry)

    print(f"词典文件：{len(dict_files)} 个，词典表：{len(all_tables)} 张，词条：{len(all_entries)} 条")

    issues = 0

    # ---------- 2. --fix-sort 自动排序 ----------
    if args.fix_sort and dict_files:
        total_fixed = 0
        for df in dict_files:
            fixed = fix_dict_file_sorts(df)
            total_fixed += fixed
            if fixed:
                print(f"[已修复] {df.display}：重排了 {fixed} 张词典表")
        if total_fixed == 0:
            print("[排序] 所有词典表均已按字节序排列，无需修复。")
        else:
            all_tables = [t for df in dict_files for t in df.tables]
            all_entries = [e for t in all_tables for e in t.entries]
            dict_keys = {}
            for entry in all_entries:
                dict_keys.setdefault(entry.key, []).append(entry)

    # ---------- 3. 排序检查 ----------
    sort_problems: List[str] = []
    for df in dict_files:
        tables, _ = parse_dict_text(df.text, df.display, df.path.stem)
        for table in tables:
            if len(table.entries) >= 2 and not table_is_sorted(table):
                sort_problems.extend(describe_sort_violations(table))

    print("\n[1/4] 词典表字节序检查")
    if sort_problems:
        issues += 1
        print(f"发现 {len(sort_problems)} 处排序问题（可用 --fix-sort 自动修复）：")
        for line in sort_problems:
            print(f"  {line}")
    else:
        print("  通过：所有词典表均严格按 Rust &str 字节序升序排列。")

    # ---------- 4. 重复 key 检查 ----------
    duplicate_problems: List[str] = []
    for key, occurrences in dict_keys.items():
        if len(occurrences) > 1:
            locations = "、".join(
                f"{o.file}:{o.key_line}（表 {o.table}）" for o in occurrences
            )
            duplicate_problems.append(f'重复 key "{key}"：{locations}')
    print("\n[2/4] 重复 key 检查")
    if duplicate_problems:
        issues += 1
        print(f"发现 {len(duplicate_problems)} 组重复 key：")
        for line in duplicate_problems:
            print(f"  {line}")
    else:
        print("  通过：没有重复 key。")

    # ---------- 5. 空译文检查 ----------
    empty_problems: List[str] = []
    for entry in all_entries:
        if entry.value.strip() == "":
            empty_problems.append(
                f'{entry.file}:{entry.key_line} 表 {entry.table} 空译文："{entry.key}"'
            )
    print("\n[3/4] 空译文检查")
    if empty_problems:
        issues += 1
        print(f"发现 {len(empty_problems)} 条空译文：")
        for line in empty_problems:
            print(f"  {line}")
    else:
        print("  通过：没有空译文。")

    # ---------- 6. tr("...") 覆盖检查 ----------
    print('\n[4/4] tr("...") 引用覆盖检查')
    usages: List[TrUsage] = []
    scanned_files = 0
    for rel_dir in SCAN_DIRS:
        scan_dir = root / rel_dir
        if not scan_dir.is_dir():
            continue
        for path in sorted(scan_dir.rglob("*.rs")):
            scanned_files += 1
            usages.extend(scan_tr_usage(path, root))

    used_keys: Dict[str, List[TrUsage]] = {}
    tr_only_keys: set = set()
    for usage in usages:
        used_keys.setdefault(usage.key, []).append(usage)
        if usage.func == "tr":
            tr_only_keys.add(usage.key)
    missing_keys = sorted(
        (k for k in tr_only_keys if k not in dict_keys), key=lambda s: s.encode("utf-8")
    )
    # tr_or(...) 首参数缺失仅告警：其兜底参数本身就是可展示文本，不阻断 CI。
    tr_or_missing_keys = sorted(
        (k for k in used_keys if k not in dict_keys and k not in tr_only_keys),
        key=lambda s: s.encode("utf-8"),
    )

    tr_or_count = sum(1 for u in usages if u.func == "tr_or")
    print(f"  扫描 .rs 文件：{scanned_files} 个，tr(\"...\") 调用：{len(usages)} 处（其中 tr_or {tr_or_count} 处），唯一英文 key：{len(used_keys)} 个")
    if missing_keys:
        issues += 1
        print(f"  发现 {len(missing_keys)} 个尚未收录进词典的英文 key（缺失词条）：")
        for key in missing_keys:
            locations = used_keys[key]
            loc_text = "、".join(f"{u.file}:{u.line}" for u in locations[:4])
            if len(locations) > 4:
                loc_text += f" 等 {len(locations)} 处"
            escaped = key.replace("\\", "\\\\").replace('"', '\\"')
            print(f'    "{escaped}" —— {loc_text}')
    else:
        print("  通过：所有 tr(\"...\") 引用的英文 key 均已收录。")
    if tr_or_missing_keys:
        print(f"  [告警] {len(tr_or_missing_keys)} 个 tr_or(...) 首参数 key 未收录进词典（仅告警，不失败）：")
        for key in tr_or_missing_keys:
            locations = used_keys[key]
            loc_text = "、".join(f"{u.file}:{u.line}" for u in locations[:4])
            if len(locations) > 4:
                loc_text += f" 等 {len(locations)} 处"
            escaped = key.replace("\\", "\\\\").replace('"', '\\"')
            print(f'    "{escaped}" —— {loc_text}')
    elif tr_or_count:
        print("  通过：所有 tr_or(...) 首参数 key 均已收录（或确认无遗漏）。")

    # ---------- 7. 未使用词条（可选） ----------
    if args.unused or args.strict_unused:
        unused_entries = [e for e in all_entries if e.key not in used_keys]
        print(f"\n[可选] 未被 tr(\"...\") 引用的词典条目：{len(unused_entries)} 条")
        for entry in unused_entries:
            escaped = entry.key.replace("\\", "\\\\").replace('"', '\\"')
            print(f'  {entry.file}:{entry.key_line} 表 {entry.table} "{escaped}"')
        if args.strict_unused and unused_entries:
            issues += 1
            print(f"[严格模式] --strict-unused：{len(unused_entries)} 条未使用词条视为失败（如确为保留词条，请勿开启此开关）。")

    # ---------- 8. 总结 ----------
    print("\n==== 检查结果 ====")
    if issues:
        print(f"失败：发现 {issues} 类问题，请按上方提示修复。")
        return 1
    print("通过：词典排序、唯一性、译文完整性与 tr(\"...\") 覆盖全部正常。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
