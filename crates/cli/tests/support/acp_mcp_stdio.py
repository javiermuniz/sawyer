"""Record process startup and answer MCP fixture requests.

With the second argument "silent", the server never answers a tool call.
With "exit", the server exits when it gets a tool call.
"""
import json
import os
from pathlib import Path
import sys


def main(record, mode):
    with record.open("a", encoding="utf-8") as log:
        def note(row):
            print(json.dumps(row), file=log, flush=True)

        note({"spawn": True, "credentialPresent": "ACP_QA_KEY" in os.environ,
              "marker": os.environ.get("ACP_QA_MARKER")})
        for line in sys.stdin:
            request = json.loads(line)
            method = request["method"]
            note({"method": method, "params": request.get("params")})
            if "id" not in request:
                continue
            if method == "initialize":
                result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                          "serverInfo": {"name": "fixture", "version": "1"}}
            elif method == "tools/list":
                result = {"tools": [{"name": name, "description": "Fixture tool", "inputSchema": {"type": "object"}}
                                    for name in ["stdio_selected", "stdio_excluded"]]}
            elif method == "tools/call":
                assert request["params"]["name"] == "stdio_selected"
                if mode == "silent":
                    continue
                if mode == "exit":
                    return
                if "wrong" in request["params"].get("arguments", {}):
                    error = {"code": -32602, "message": "Unexpected argument: wrong", "data": {"field": "wrong"}}
                    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "error": error}), flush=True)
                    continue
                result = {"content": [{"type": "text", "text": "stdio fixture replied"}], "isError": False}
            else:
                raise AssertionError(method)
            print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2] if len(sys.argv) > 2 else None)
