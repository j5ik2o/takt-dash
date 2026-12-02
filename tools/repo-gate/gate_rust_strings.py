"""Rust の文字列リテラル行継続（\\）による ASCII トークン連結を検出する検査。

Rust の文字列リテラル末尾の `\\` は改行と次行の先頭空白をすべて削除するため、
`headRefOid\\` の次行に `        reviewThreads` と書くと `headRefOidreviewThreads` に
連結される（PR #526 の GraphQL クエリ不具合など）。
`\\` の直前が非エスケープの ASCII 単語文字（[A-Za-z0-9_]）で、次行の最初の非空白文字も
ASCII 単語文字である行継続を違反として報告する。
"""
import re
from pathlib import Path

from gate_common import GateError

ASCII_WORD = re.compile(r"[A-Za-z0-9_]")
HEX_DIGITS = frozenset("0123456789abcdefABCDEF")
RUST_SCAN_DIRS = ("backend", "frontend/cli")


def _is_ascii_word(char):
    return bool(char) and ASCII_WORD.fullmatch(char) is not None


def _skip_block_comment(text, index):
    depth = 1
    length = len(text)
    index += 2
    while index < length and depth > 0:
        if text[index : index + 2] == "/*":
            depth += 1
            index += 2
        elif text[index : index + 2] == "*/":
            depth -= 1
            index += 2
        else:
            index += 1
    return index


def _raw_string_hashes(text, index):
    """raw 文字列リテラル（r\"...\", br#\"...\"#, cr#\"...\"#）なら # の個数と開始位置を返す。"""
    length = len(text)
    cursor = index
    if text[cursor] in ("b", "c") and cursor + 1 < length and text[cursor + 1] == "r":
        cursor += 2
    elif text[cursor] == "r":
        cursor += 1
    else:
        return None
    if index > 0 and _is_ascii_word(text[index - 1]):
        return None
    hashes = 0
    while cursor < length and text[cursor] == "#":
        hashes += 1
        cursor += 1
    if cursor < length and text[cursor] == '"':
        return hashes, cursor + 1
    return None


def _skip_raw_string(text, start, hashes):
    closing = '"' + ("#" * hashes)
    end = text.find(closing, start)
    return len(text) if end == -1 else end + len(closing)


def _skip_char_literal(text, index):
    length = len(text)
    if index + 1 >= length:
        return None
    if text[index + 1] == "\\":
        if index + 2 >= length:
            return None
        end, _ = _consume_escape(text, index + 1)
        if end < length and text[end] == "'":
            return end + 1
        return None
    if index + 2 < length and text[index + 2] == "'" and text[index + 1] != "\n":
        return index + 3
    return None


def _token_after(text, index):
    end = index
    length = len(text)
    while end < length and _is_ascii_word(text[end]):
        end += 1
    return text[index:end]


def _consume_escape(text, index):
    """バックスラッシュエスケープ全体を消費し、(次位置, デコード後文字または None) を返す。"""
    length = len(text)
    nxt = text[index + 1]
    if nxt == "x" and index + 3 < length:
        digits = text[index + 2 : index + 4]
        if all(ch in HEX_DIGITS for ch in digits):
            return index + 4, chr(int(digits, 16))
    if nxt == "u" and index + 2 < length and text[index + 2] == "{":
        close = text.find("}", index + 3)
        if close != -1:
            raw = text[index + 3 : close].replace("_", "")
            if raw and len(raw) <= 6 and all(ch in HEX_DIGITS for ch in raw):
                codepoint = int(raw, 16)
                if codepoint <= 0x10FFFF:
                    return close + 1, chr(codepoint)
    return index + 2, None


def _next_boundary_char(text, cursor):
    length = len(text)
    if cursor >= length:
        return None, False
    if text[cursor] == "\\" and cursor + 1 < length and text[cursor + 1] not in ("\n", "\r"):
        _, decoded = _consume_escape(text, cursor)
        return decoded, True
    return text[cursor], False


def _is_line_continuation(text, index):
    length = len(text)
    if index >= length or text[index] != "\\" or index + 1 >= length:
        return False
    nxt = text[index + 1]
    return nxt == "\n" or (nxt == "\r" and index + 2 < length and text[index + 2] == "\n")


def _scan_string_literal(text, start, rel_path, findings):
    """通常・バイト・C 文字列リテラルを走査し、トークン連結する行継続を収集する。"""
    length = len(text)
    index = start
    prev_literal_char = None
    prev_token = ""
    while index < length:
        char = text[index]
        if char == '"':
            return index + 1
        if char != "\\":
            prev_literal_char = char
            prev_token = (prev_token + char) if _is_ascii_word(char) else ""
            index += 1
            continue
        if index + 1 >= length:
            return length
        if _is_line_continuation(text, index):
            line_no = text.count("\n", 0, index) + 1
            cursor = index + (3 if text[index + 1] == "\r" else 2)
            while cursor < length and text[cursor] in (" ", "\t", "\n", "\r"):
                cursor += 1
            if _is_line_continuation(text, cursor):
                index = cursor
                continue
            next_char, next_was_escape = _next_boundary_char(text, cursor)
            if (
                prev_literal_char is not None
                and _is_ascii_word(prev_literal_char)
                and next_char is not None
                and _is_ascii_word(next_char)
            ):
                before = prev_token or prev_literal_char
                after = next_char if next_was_escape else _token_after(text, cursor)
                findings.append(
                    f"{rel_path}:{line_no}: Rust 文字列の行継続 `\\` が "
                    f"`{before}` と `{after}` を `{before}{after}` に連結します。"
                    " `\\` の直前に空白を入れるか、concat!(...) または raw 文字列を使ってください"
                )
            index = cursor
            prev_literal_char = None
            prev_token = ""
            continue
        index, prev_literal_char = _consume_escape(text, index)
        if prev_literal_char is not None and _is_ascii_word(prev_literal_char):
            prev_token += prev_literal_char
        else:
            prev_token = ""
    return length


def find_glued_continuations(text, rel_path):
    """Rust ソース文字列から、ASCII トークンを連結する文字列行継続の一覧を返す。"""
    findings = []
    length = len(text)
    index = 0
    while index < length:
        if text[index : index + 2] == "//":
            nl = text.find("\n", index + 2)
            index = length if nl == -1 else nl + 1
            continue
        if text[index : index + 2] == "/*":
            index = _skip_block_comment(text, index)
            continue
        raw = _raw_string_hashes(text, index)
        if raw is not None:
            hashes, body_start = raw
            index = _skip_raw_string(text, body_start, hashes)
            continue
        if text[index] == "'":
            end = _skip_char_literal(text, index)
            index = end if end is not None else index + 1
            continue
        if text[index] == '"':
            index = _scan_string_literal(text, index + 1, rel_path, findings)
            continue
        index += 1
    return findings


def check_rust_strings(root):
    """backend と frontend/cli 配下の全 .rs ファイルを検査し、違反があれば GateError を送出する。"""
    root = Path(root)
    scanned = 0
    findings = []
    for rel_dir in RUST_SCAN_DIRS:
        base = root / rel_dir
        if not base.is_dir():
            continue
        for path in sorted(base.rglob("*.rs")):
            rel_parts = path.relative_to(base).parts
            if "target" in rel_parts:
                continue
            scanned += 1
            rel_path = path.relative_to(root).as_posix()
            findings.extend(find_glued_continuations(path.read_text(encoding="utf-8"), rel_path))
    if findings:
        raise GateError("\n".join(findings))
    return {"rust_files": scanned}
