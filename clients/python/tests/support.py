"""An in-memory server end for driving a `Client` message by message."""

from __future__ import annotations

import asyncio
import json
from typing import Any

from ag_harness import Client

TIMEOUT = 5
"""Longest wait for a message the client should send, in seconds."""


class FakeServer:
    """The server end of a connection: it reads what the client writes and
    feeds the client's reader the lines the test sends.
    """

    def __init__(self) -> None:
        self.broken = False
        self.closed = False
        self.reader = asyncio.StreamReader()
        self._received: asyncio.Queue[dict[str, Any]] = asyncio.Queue()

    def client(self, **options: Any) -> Client:
        """Returns a client connected to this server."""
        return Client(self.reader, self, **options)

    def write(self, data: bytes) -> None:
        for line in data.decode().splitlines():
            self._received.put_nowait(json.loads(line))

    async def drain(self) -> None:
        if self.broken:
            raise BrokenPipeError("the server stopped reading")

    def close(self) -> None:
        self.closed = True

    def send(self, message: dict[str, Any]) -> None:
        """Sends `message` to the client as one line."""
        self.send_line(json.dumps(message) + "\n")

    def send_line(self, text: str) -> None:
        """Sends `text` to the client as is."""
        self.reader.feed_data(text.encode())

    def end(self) -> None:
        """Closes the client's input."""
        self.reader.feed_eof()

    async def receive(self) -> dict[str, Any]:
        """Returns the next message the client sent."""
        return await asyncio.wait_for(self._received.get(), TIMEOUT)

    def idle(self) -> bool:
        """Returns whether the client sent nothing that was not received."""
        return self._received.empty()

    async def answer(self, method: str, result: Any) -> dict[str, Any]:
        """Answers the client's next request, which must call `method`, with
        `result`, and returns the request.
        """
        request = await self.receive()
        assert request["method"] == method, request
        self.send({"jsonrpc": "2.0", "id": request["id"], "result": result})

        return request

    async def fail(self, method: str, error: dict[str, Any]) -> dict[str, Any]:
        """Answers the client's next request, which must call `method`, with
        `error`, and returns the request.
        """
        request = await self.receive()
        assert request["method"] == method, request
        self.send({"jsonrpc": "2.0", "id": request["id"], "error": error})

        return request

    def event(self, run: str, kind: dict[str, Any], seq: int = 0) -> None:
        """Sends the `run/event` notification of `run` with `kind`."""
        event = {"at": 0, "kind": kind, "run": run, "seq": seq}
        self.send({"jsonrpc": "2.0", "method": "run/event", "params": {"event": event, "session": "s"}})

    def server_request(self, request_id: str, method: str, params: dict[str, Any]) -> None:
        """Sends the server request `method` with `params`."""
        self.send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})

    async def shut_down(self, client: Client) -> dict[str, Any]:
        """Closes `client`, answering its `shutdown` and ending its input, and
        returns the request.
        """
        closing = asyncio.create_task(client.close())
        request = await self.answer("shutdown", {})
        self.end()
        await asyncio.wait_for(closing, TIMEOUT)

        return request


def completed(error: dict[str, Any] | None = None) -> dict[str, Any]:
    """Returns a `completed` event kind carrying `error`."""
    usage = {"input": 1, "output": 1, "cache_read": 0, "cache_write": None, "reasoning": 0, "unreported_requests": 0}

    return {"type": "completed", "cost": None, "error": error, "usage": usage}


def output(value: Any, kind: str = "text") -> dict[str, Any]:
    """Returns the `item_completed` event kind of the output `value`."""
    return {"type": "item_completed", "id": 1, "item": {"type": "output", "output": {"type": kind, "value": value}}}
