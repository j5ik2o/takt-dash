"""prod-check の検査の結果の形。prod_check.py と prod_deploy.py で共有する。"""

PASS, FAIL, UNKNOWN, WARN = "OK", "NG", "UNKNOWN", "WARN"


class Result:
    def __init__(self, name, status, detail):
        self.name = name
        self.status = status
        self.detail = detail
