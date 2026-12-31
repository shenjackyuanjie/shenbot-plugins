"""用合成配置验证账号固定策略与本机页面访问边界；不访问真实账号及数据库。"""

import json
import tempfile
import threading
import unittest
from http.client import HTTPConnection
from pathlib import Path
from unittest.mock import patch

import archive
import server
import yaml


class DashboardTests(unittest.TestCase):
    def test_pinned_account_and_private_fields(self):
        def account(name):
            return {
                "id": name,
                "credential": {
                    "type": "oauth",
                    "email": name + "@example.invalid",
                    "accountId": "synthetic-id",
                    "access": "synthetic-secret",
                    "expires": 2208988800000,
                },
            }

        accounts = [account("current"), account("selected")]
        payload = {"version": 1, "activeId": "current", "accounts": accounts}
        record = {"kind": "grant", "payload": payload}
        root = {"version": 1, "records": {"codex-subscription/accounts": record}}
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "image.toml"
            (path.parent / ".credentials.yaml").write_text(
                yaml.safe_dump(root), encoding="utf-8"
            )
            c = {
                "dsh_home": folder,
                "dsh_account_email": "SELECTED@example.invalid",
                "pg_connection": "synthetic-secret",
                "gemini_api_key": "synthetic-secret",
                "moss_api_key": "synthetic-secret",
            }
            view = archive.settings(path, c)
            moss = next(ch for ch in view["channels"] if ch["name"] == "moss")
            self.assertTrue(moss["configured"])
            self.assertTrue(view["login"]["email"].startswith("se"))
            for private in ("synthetic-secret", "synthetic-id", "selected@", folder):
                self.assertNotIn(private, json.dumps(view))
            c["dsh_account_email"] = "missing@example.invalid"
            self.assertEqual(archive.settings(path, c)["login"]["state"], "未匹配账号")

    def test_untrusted_page_cannot_read_archive(self):
        with server.Server(("127.0.0.1", 0), server.Handler) as httpd:
            httpd.config_path = Path("unused")
            worker = threading.Thread(target=httpd.serve_forever, daemon=True)
            worker.start()
            try:
                with patch.object(
                    archive, "config", return_value={"image_backend": "openai"}
                ):
                    for headers, expected in [
                        ({"Sec-Fetch-Site": "cross-site"}, 403),
                        (
                            {"Host": "other.invalid", "Sec-Fetch-Site": "same-origin"},
                            403,
                        ),
                        ({"Sec-Fetch-Site": "same-origin"}, 200),
                    ]:
                        conn = HTTPConnection(*httpd.server_address, timeout=3)
                        try:
                            conn.request("GET", "/api/overview", headers=headers)
                            response = conn.getresponse()
                            self.assertEqual(response.status, expected)
                            if expected == 200:
                                self.assertIsNone(json.loads(response.read())["stats"])
                        finally:
                            conn.close()
            finally:
                httpd.shutdown()
                worker.join()
