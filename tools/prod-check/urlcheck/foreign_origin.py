"""書き込み境界の検査で使う、接続先とは別ホストの Origin を組み立てる補助。

受信側（`frontend/web/app/api/decisions/_shared.ts`）は Origin を `new URL()` で
解析し、解析できない値もホスト不一致も 403 にする。解析できない値ではホスト
比較に到達しないため、IPv4 に接頭辞を付ける形は検査にならない。
"""
from urllib.parse import urlsplit

# 別オリジンに使う試験用ホスト名。`.invalid` は RFC 2606 の予約名で実在しない。
FOREIGN_ORIGIN_HOST = "takt-dash-prod-check.invalid"


def foreign_origin(base_url):
    """URL として解析でき、接続先とは別のホストを持つ Origin を作る。

    解析に失敗する値を返さないよう、ホスト名の定数にはスキームを含めない。
    予約名を使い、スキームとポートだけ接続先から引き継ぐ。
    """
    if not isinstance(base_url, str) or not base_url.strip():
        raise ValueError("接続先 URL が空です")
    if any(ch.isspace() for ch in base_url):
        raise ValueError("接続先 URL に空白が含まれています: {}".format(base_url))
    parts = urlsplit(base_url)
    scheme = parts.scheme.lower()
    if scheme not in ("http", "https"):
        raise ValueError("接続先 URL のスキームが不正です: {}".format(base_url))
    hostname = (parts.hostname or "").lower()
    if not hostname:
        raise ValueError("接続先 URL にホスト名がありません: {}".format(base_url))
    if hostname.rstrip(".") == FOREIGN_ORIGIN_HOST:
        raise ValueError(
            "接続先が試験用ホスト名と同じため別オリジンを作れません: {}".format(base_url)
        )
    port = parts.port
    if port is not None and port <= 0:
        raise ValueError("接続先 URL のポートが不正です: {}".format(base_url))
    port_suffix = ":{}".format(port) if port is not None else ""
    return "{}://{}{}".format(scheme, FOREIGN_ORIGIN_HOST, port_suffix)
