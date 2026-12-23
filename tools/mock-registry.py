#!/usr/bin/env python3
"""The two calls of a Confluent-compatible schema registry that cobdata makes,
for testing without one: register a schema, and get a schema by its id."""
import http.server
import json
import re
import sys

schemas = []


class Handler(http.server.BaseHTTPRequestHandler):
    def answer(self, status, body):
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/vnd.schemaregistry.v1+json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if not re.fullmatch(r"/subjects/[^/]+/versions", self.path):
            return self.answer(404, {"error_code": 404, "message": "HTTP 404 Not Found"})
        json.loads(body["schema"])
        if body["schema"] not in schemas:
            schemas.append(body["schema"])
        self.answer(200, {"id": schemas.index(body["schema"]) + 1})

    def do_GET(self):
        m = re.fullmatch(r"/schemas/ids/(\d+)", self.path)
        if m and 0 < int(m[1]) <= len(schemas):
            return self.answer(200, {"schema": schemas[int(m[1]) - 1]})
        if self.path == "/subjects":
            return self.answer(200, [])
        self.answer(404, {"error_code": 40403, "message": "Schema not found"})

    def log_message(self, *args):
        pass


http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
