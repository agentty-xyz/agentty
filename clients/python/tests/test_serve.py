"""The client against a real `ag-harness serve` process, whose model is a
scripted OpenAI-compatible provider served from this process.

`AG_HARNESS_BIN` names the server binary, such as `target/debug/ag-harness`;
the test is skipped when it is unset.
"""

from __future__ import annotations

import asyncio
import json
import os
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

from ag_harness import Client, tool

from .support import TIMEOUT

BINARY = os.environ.get("AG_HARNESS_BIN")

stored: dict[str, str] = {}


@tool
def lookup(key: str) -> str:
    """Returns the value stored under `key`."""
    return {"a": "value-of-a"}[key]


@tool
def remember(key: str, value: str) -> str:
    """Stores `value` under `key`."""
    stored[key] = value
    return "stored"


class Provider(BaseHTTPRequestHandler):
    """Answers a request whose last message is a tool result with text, and
    any other with a call of the tool its last prompt names.
    """

    bodies: list[str] = []

    def do_POST(self) -> None:
        body = self.rfile.read(int(self.headers["Content-Length"])).decode()
        self.bodies.append(body)
        last = json.loads(body)["messages"][-1]
        if last["role"] == "tool":
            message: dict[str, Any] = {"content": "The tool answered."}
            finish = "stop"
        elif "Remember" in json.dumps(last):
            message = self._call("remember", {"key": "k", "value": "v"})
            finish = "tool_calls"
        else:
            message = self._call("lookup", {"key": "a"})
            finish = "tool_calls"
        response = {
            "choices": [{"finish_reason": finish, "message": message}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7},
        }
        encoded = json.dumps(response).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)

    def log_message(self, *_: Any) -> None:
        pass

    @staticmethod
    def _call(name: str, arguments: dict[str, str]) -> dict[str, Any]:
        call = {"id": f"call-{name}", "type": "function", "function": {"name": name, "arguments": json.dumps(arguments)}}
        return {"content": None, "tool_calls": [call]}


@unittest.skipUnless(BINARY, "set AG_HARNESS_BIN to an `ag-harness` binary")
class ServeTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self) -> None:
        Provider.bodies = []
        self.provider = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
        threading.Thread(target=self.provider.serve_forever, daemon=True).start()
        self.storage = tempfile.TemporaryDirectory()
        root = Path(self.storage.name)
        self.environment = {
            "PATH": os.environ.get("PATH", ""),
            "AG_HARNESS_ROOT": str(root),
            "CHATGPT_AUTH_FILE": str(root / "chatgpt.json"),
            "OPENAI_COMPATIBLE_BASE_URL": f"http://127.0.0.1:{self.provider.server_port}",
            "OPENAI_COMPATIBLE_CONTEXT_WINDOW": "40960",
        }

    async def asyncTearDown(self) -> None:
        await asyncio.to_thread(self.provider.shutdown)
        self.provider.server_close()
        self.storage.cleanup()

    async def test_runs_call_client_tools(self) -> None:
        # Act
        async with await Client.start(executable=BINARY, env=self.environment) as client:
            session = await client.create_session("openai-compatible/local", tools=[lookup, remember])
            events = [event async for event in session.run("Look up a")]
            answer = await asyncio.wait_for(session.run("Remember v under k").result(), TIMEOUT)
            transcript = await session.transcript()

        # Assert
        kinds = [event["kind"]["type"] for event in events]
        self.assertIn("tool_call_requested", kinds)
        self.assertEqual(kinds[-1], "completed")
        self.assertIsNone(events[-1]["kind"].get("error"))
        self.assertTrue(any("value-of-a" in body for body in Provider.bodies), "the model reads the output")
        self.assertIn('"name":"lookup"', Provider.bodies[0], "the model is offered the tool")
        self.assertEqual(answer, "The tool answered.")
        self.assertEqual(stored, {"k": "v"})
        self.assertEqual([turn["status"] for turn in transcript], ["completed", "completed"])
