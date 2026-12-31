"""绘图插件本地只读看板。运行：python tools/image_dashboard/server.py"""

import argparse
import io
import json
import re
import threading
from functools import lru_cache
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qsl, urlsplit
from uuid import UUID

import archive
import psycopg
from PIL import Image, ImageOps

ROOT = Path(__file__).resolve().parent
STATIC = {
    "/": ("index.html", "text/html; charset=utf-8"),
    "/app.js": ("app.js", "text/javascript; charset=utf-8"),
    "/style.css": ("style.css", "text/css; charset=utf-8"),
}
TYPES = {"image/png": "png", "image/jpeg": "jpg", "image/webp": "webp"}
IMAGES = threading.BoundedSemaphore(3)
QUERIES = threading.BoundedSemaphore(6)


def load_image(path, job, role, pos):
    with archive.connect(archive.config(path)) as db:
        item = archive.asset(db, job, role, pos)
    if not item or item["media_type"] not in TYPES:
        raise FileNotFoundError
    return item["media_type"], item["data"]


@lru_cache(maxsize=128)
def thumb(path, job, role, pos):
    _, data = load_image(path, job, role, pos)
    with Image.open(io.BytesIO(data), formats=("PNG", "JPEG", "WEBP")) as image:
        if image.width * image.height > 48000000:
            raise ValueError
        image.thumbnail((560, 560))
        out = io.BytesIO()
        ImageOps.exif_transpose(image).save(out, format="WEBP", quality=82, method=2)
        return out.getvalue()


class Handler(BaseHTTPRequestHandler):
    # 搜索词、编号、配置和数据异常不进入访问日志。
    def log_message(self, *args):
        pass

    def respond(self, code, body=b"", mime="text/plain; charset=utf-8", download=None):
        self.send_response(code)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Cross-Origin-Resource-Policy", "same-origin")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header(
            "Content-Security-Policy",
            "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        )
        if download:
            self.send_header(
                "Content-Disposition", f'attachment; filename="{download}"'
            )
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        try:
            self.route()
        except (BrokenPipeError, ConnectionResetError):
            pass
        except FileNotFoundError:
            self.respond(404)
        except (
            OSError,
            ValueError,
            KeyError,
            TypeError,
            AttributeError,
            psycopg.Error,
            Image.DecompressionBombError,
        ):
            self.respond(503)

    def route(self):
        host = f"127.0.0.1:{self.server.server_port}"
        if (
            self.headers.get("Host") != host
            or self.headers.get("Origin", "http://" + host) != "http://" + host
        ):
            return self.respond(403)
        url = urlsplit(self.path)
        if url.path in STATIC:
            filename, mime = STATIC[url.path]
            return self.respond(200, (ROOT / filename).read_bytes(), mime)
        # 只有从本机页面发出的同源浏览器请求可取数据，拒绝直接导航和跨站嵌入。
        if self.headers.get("Sec-Fetch-Site") != "same-origin":
            return self.respond(403)
        path = self.server.config_path
        image = re.fullmatch(
            r"/(thumb|image|download)/([a-f0-9-]{36})/(original|reference|delivery)/([0-9]{1,3})",
            url.path,
        )
        if image:
            kind, ident, role, position = image.groups()
            args = (path, UUID(ident), role, int(position))
            with IMAGES:
                if kind == "thumb":
                    return self.respond(200, thumb(*args), "image/webp")
                mime, data = load_image(*args)
                filename = (
                    f"{ident[:8]}-{role}-{position}.{TYPES[mime]}"
                    if kind == "download"
                    else None
                )
                return self.respond(200, data, mime, filename)
        job = re.fullmatch(r"/api/job/([0-9a-f-]{36})", url.path)
        if not job and url.path not in ("/api/jobs", "/api/overview"):
            return self.respond(404)
        with QUERIES:
            cfg = archive.config(path)
            if url.path == "/api/overview":
                data = {"settings": archive.settings(path, cfg), "stats": None}
                try:
                    with archive.connect(cfg) as db:
                        data["stats"] = archive.summary(db)
                except (KeyError, psycopg.Error):
                    pass
            else:
                with archive.connect(cfg) as db:
                    if job:
                        data = archive.detail(db, UUID(job[1]))
                    else:
                        data = archive.jobs(
                            db, dict(parse_qsl(url.query, max_num_fields=10))
                        )
        if data is None:
            return self.respond(404)
        self.respond(
            200,
            json.dumps(data, default=str, ensure_ascii=False).encode(),
            "application/json; charset=utf-8",
        )


class Server(ThreadingHTTPServer):
    request_queue_size = 32
    allow_reuse_address = False

    def get_request(self):
        sock, addr = super().get_request()
        sock.settimeout(15)
        return sock, addr

    def handle_error(self, request, client_address):
        print("看板请求处理失败，已隐藏请求参数。", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--config", type=Path, default=ROOT.parents[1] / "config/image.toml"
    )
    parser.add_argument("--port", type=int, default=18632)
    args = parser.parse_args()
    try:
        archive.config(args.config)["pg_connection"]
    except (ValueError, OSError, KeyError, TypeError):
        parser.error("请检查 image 配置文件及 pg_connection 字段")
    with Server(("127.0.0.1", args.port), Handler) as server:
        server.config_path = args.config.resolve()
        print(
            f"绘图看板 http://127.0.0.1:{server.server_port}/ （本机只读，Ctrl+C 退出）",
            flush=True,
        )
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
