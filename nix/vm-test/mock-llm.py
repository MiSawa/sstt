import json
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MODE_FILE = "/tmp/mock-mode"
REQUEST_LOG = "/tmp/mock-requests.jsonl"
REPLY = "REFINED fellow Americans"
TRANSCRIPTION_LOG = "/tmp/mock-transcriptions.jsonl"
TRANSCRIPTION = "ZQMOCKSTT other words"
REWRITE_REPLY = "ZQREWRITE"
LONG_REWRITE_REPLY = "ZQLONG " + "0123456789 " * 12 + "\nZQTAIL"


def mode():
    try:
        with open(MODE_FILE) as f:
            return f.read().strip()
    except FileNotFoundError:
        return "error"


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        if self.path.endswith("/audio/transcriptions"):
            with open(TRANSCRIPTION_LOG, "a") as f:
                f.write(json.dumps({"path": self.path, "bytes": len(body)}) + "\n")
            self.reply(200, "application/json", json.dumps({"text": TRANSCRIPTION}).encode())
            return
        with open(REQUEST_LOG, "a") as f:
            f.write(body.decode() + "\n")
        current = mode()
        try:
            if current == "error":
                self.reply(500, "application/json", b'{"error":"mock failure"}')
                return
            if current == "delay":
                time.sleep(5)
            if current == "stall":
                time.sleep(30)
            request = json.loads(body)
            reply = self.reply_text(request, current)
            self.stream(reply) if request.get("stream") else self.whole(reply)
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True

    def reply(self, status, content_type, payload):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def reply_text(self, request, current):
        if "<instruction>" not in request["messages"][-1]["content"]:
            return REPLY
        return LONG_REWRITE_REPLY if current == "long" else REWRITE_REPLY

    def whole(self, reply):
        payload = json.dumps({"choices": [{"message": {"content": reply}}]}).encode()
        self.reply(200, "application/json", payload)

    def stream(self, reply):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True
        events = [
            ": keepalive",
            'data: {"choices":[{"delta":{"role":"assistant","content":null}}]}',
            'data: {"choices":[{"delta":{"reasoning_content":"thinking"}}]}',
            'data: {"choices":[{"delta":{"content":"<think>hidden</think>"}}]}',
            'data: {"choices":[{"delta":{"content":%s}}]}' % json.dumps(reply),
            'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}',
            "data: [DONE]",
        ]
        for event in events:
            self.wfile.write((event + "\n\n").encode())
            self.wfile.flush()


ThreadingHTTPServer(("127.0.0.1", 8081), Handler).serve_forever()
