import json, sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MERMAID = "flowchart TD\n    A[开始] --> B{判断}\n    B -->|是| C[结束]"

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, fmt, *args):
        pass
    def _read_body(self):
        n = int(self.headers.get("Content-Length", 0))
        return self.rfile.read(n) if n else b""
    def do_POST(self):
        body = self._read_body()
        try:
            payload = json.loads(body or b"{}")
        except Exception:
            payload = {}
        stream = payload.get("stream", False)
        if stream:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "close")
            self.end_headers()
            chunks = ["```mermaid\n", "flowchart TD\n", "    A[开始] --> B{判断}\n", "    B -->|是| C[结束]\n", "```"]
            for c in chunks:
                data = {"choices": [{"delta": {"content": c}}]}
                self.wfile.write(("data: " + json.dumps(data) + "\n\n").encode())
                self.wfile.flush()
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
            self.close_connection = True
        else:
            content = "这是生成的图：\n```mermaid\n" + MERMAID + "\n```"
            resp = {"choices": [{"message": {"content": content}}]}
            data = json.dumps(resp).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
    def do_GET(self):
        data = b'{"ok": true}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

ThreadingHTTPServer(("127.0.0.1", 3457), Handler).serve_forever()
