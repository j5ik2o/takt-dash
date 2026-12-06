"""quint run --mbt --out-itf の跡から、見た状態と遷移の数を数える（issue #336 の検査の大きさ）。

使い方: python3 -I specs/quint/count_itf_states.py <ITF のディレクトリ>
出力: traces=<本数> states=<異なる状態の数> transitions=<異なる (前の状態, 次の状態) の組の数>

状態は、`#` で始まる欄（ITF の meta）と `mbt::` で始まる欄（action の名前と nondet の選択）を除いた
変数の値で比べる。数は乱数の跡で見たものだけで、到達しうる状態の総数ではない（下限）。
"""

import json
import pathlib
import sys


def normalize(state: dict) -> str:
    kept = {k: v for k, v in state.items() if not k.startswith("#") and not k.startswith("mbt::")}
    return json.dumps(kept, sort_keys=True, separators=(",", ":"))


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: count_itf_states.py <itf-dir>", file=sys.stderr)
        return 2
    files = sorted(pathlib.Path(sys.argv[1]).glob("*.itf.json"))
    states: set[str] = set()
    transitions: set[tuple[str, str]] = set()
    for path in files:
        trace = json.loads(path.read_text(encoding="utf-8"))
        previous = None
        for state in trace["states"]:
            current = normalize(state)
            states.add(current)
            if previous is not None and previous != current:
                transitions.add((previous, current))
            previous = current
    print(f"traces={len(files)} states={len(states)} transitions={len(transitions)}")
    return 0 if files else 1


if __name__ == "__main__":
    sys.exit(main())
