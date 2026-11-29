"""Async client of the unstable ``ag-harness serve`` JSON-RPC 2.0 protocol."""

from __future__ import annotations

import asyncio
import contextlib
import inspect
import itertools
import json
import logging
import os
from collections.abc import AsyncIterator, Awaitable, Callable, Iterable, Mapping
from typing import Any, Protocol, Self

from . import protocol
from .tools import Tool, ToolFailed

LOGGER = logging.getLogger("ag_harness")

LINE_LIMIT = 64 * 1024 * 1024
"""Longest message line the client reads from a server process, in bytes."""

SERVER_ERROR = -32_000
"""JSON-RPC code of the error answer the client sends when its approver fails."""

APPROVAL_METHOD = "approval/decide"
"""Method of the server request that asks the client to decide on a tool call."""

TOOL_METHOD = "tool/call"
"""Method of the server request that asks the client to run one of its tools."""

PROTOCOL_VERSION = 1
"""Version of the ``serve`` protocol this client speaks, checked by :meth:`Client.initialize`."""

type Approver = Callable[
    [protocol.ApprovalParams],
    protocol.ApprovalDecision | Awaitable[protocol.ApprovalDecision],
]
"""Decides on a tool call that changes state, given the ``approval/decide`` parameters."""


class HarnessError(Exception):
    """The server answered a request with a JSON-RPC error."""

    def __init__(self, error: protocol.ErrorObject) -> None:
        super().__init__(error["message"])
        self.code: int = error["code"]
        self.data: protocol.ErrorData | None = error.get("data")

    @property
    def kind(self) -> protocol.ErrorKind | None:
        """The harness's classification of the failure, if it gave one."""
        return self.data["kind"] if self.data else None

    @property
    def retryable(self) -> bool:
        """Whether retrying the same request later may succeed."""
        return bool(self.data and self.data["retryable"])


class RunFailed(Exception):
    """A run ended with a failure instead of an output."""

    def __init__(self, failure: protocol.RunFailure) -> None:
        super().__init__(failure["message"])
        self.failure = failure

    @property
    def kind(self) -> protocol.ErrorKind:
        """The failure's classification, such as ``cancelled``."""
        return self.failure["kind"]


class UnsupportedProtocol(Exception):
    """The server speaks a protocol version this client was not written for."""

    def __init__(self, initialized: protocol.Initialized) -> None:
        super().__init__(
            f"the server speaks protocol version {initialized['protocol_version']}, "
            f"this client speaks {PROTOCOL_VERSION}"
        )
        self.initialized = initialized


class ServerClosed(ConnectionError):
    """The server's output ended before the client got what it waited for."""


def allow() -> protocol.ApprovalDecisionAllow:
    """Runs the call with the model's arguments."""
    return {"decision": "allow"}


def allow_with(arguments: Mapping[str, Any]) -> protocol.ApprovalDecisionAllowWith:
    """Runs the call with ``arguments`` instead of the model's."""
    return {"decision": "allow_with", "arguments": dict(arguments)}


def deny(feedback: str) -> protocol.ApprovalDecisionDeny:
    """Does not run the call; the model reads ``feedback`` as its result."""
    return {"decision": "deny", "feedback": feedback}


class Reader(Protocol):
    """Where the client reads the server's messages, one JSON line each."""

    async def readline(self) -> bytes: ...


class Writer(Protocol):
    """Where the client writes its messages, one JSON line each."""

    def write(self, data: bytes) -> object: ...

    async def drain(self) -> None: ...

    def close(self) -> object: ...


class Client:
    """A connection to one ``ag-harness serve`` process.

    Start one with :meth:`start`, use it as an async context manager so it
    shuts the server down, and open sessions with :meth:`create_session` or
    :meth:`resume_session`. The client answers the server's requests itself:
    ``tool/call`` with the session's :class:`~ag_harness.Tool`, and
    ``approval/decide`` with ``approve``, or by denying every call when it
    is ``None``. :meth:`start` performs the ``initialize`` handshake; a
    client built directly on a connection calls :meth:`initialize` before
    anything else.
    """

    def __init__(
        self,
        reader: Reader,
        writer: Writer,
        *,
        approve: Approver | None = None,
        process: asyncio.subprocess.Process | None = None,
    ) -> None:
        """Speaks the protocol over ``reader`` and ``writer``, such as a
        socket's streams; :meth:`start` connects to a new server process.
        """
        self._approve = approve
        self.initialized: protocol.Initialized | None = None
        """The server's ``initialize`` answer, once :meth:`initialize` succeeded."""
        self._closed: ServerClosed | None = None
        self._events: dict[str, asyncio.Queue[protocol.RunEvent | ServerClosed]] = {}
        self._ids = itertools.count(1)
        self._pending: dict[int, asyncio.Future[Any]] = {}
        self._process = process
        self._reader = reader
        self._tasks: dict[str | None, set[asyncio.Task[None]]] = {}
        self._tools: dict[str, dict[str, Tool]] = {}
        self._write_lock = asyncio.Lock()
        self._writer = writer
        self._listener = asyncio.create_task(self._listen())

    @classmethod
    async def start(
        cls,
        *arguments: str,
        executable: str | os.PathLike[str] = "ag-harness",
        env: Mapping[str, str] | None = None,
        cwd: str | os.PathLike[str] | None = None,
        approve: Approver | None = None,
    ) -> Client:
        """Starts ``executable serve *arguments`` and connects to it.

        ``arguments`` are ``serve`` options such as ``--read-dir`` and
        ``--allow-write``. The server reads provider credentials from
        ``env``, or this process's environment when it is ``None``, and
        writes its diagnostics to this process's standard error. The
        client performs the ``initialize`` handshake before it returns; when
        that fails, the server is shut down and the error is raised; when
        it is cancelled, the server process is killed.
        """
        process = await asyncio.create_subprocess_exec(
            os.fspath(executable),
            "serve",
            *arguments,
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            env=None if env is None else dict(env),
            cwd=cwd,
            limit=LINE_LIMIT,
        )
        assert process.stdout is not None and process.stdin is not None

        client = cls(process.stdout, process.stdin, approve=approve, process=process)
        try:
            await client.initialize()
        except Exception:
            await client.close()
            raise
        except BaseException:
            # Cancelled or interrupted: a polite shutdown could wait forever
            # on a server that never answers, so stop the process instead.
            client._writer.close()
            with contextlib.suppress(ProcessLookupError):
                process.kill()
            await process.wait()
            raise

        return client

    async def initialize(self) -> protocol.Initialized:
        """Performs the ``initialize`` handshake and returns the server's answer.

        Raises :class:`UnsupportedProtocol` when the server speaks another
        protocol version, since the message shapes may then differ.
        """
        params: protocol.InitializeParams = {}
        initialized: protocol.Initialized = await self.request("initialize", params)
        if initialized["protocol_version"] != PROTOCOL_VERSION:
            raise UnsupportedProtocol(initialized)
        self.initialized = initialized

        return initialized

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.close()

    async def create_session(
        self,
        model: str | protocol.ModelChoice,
        *,
        schema: Mapping[str, Any] | None = None,
        system_prompt: str | None = None,
        session: str | None = None,
        store: str | os.PathLike[str] | None = None,
        tools: Iterable[Tool] = (),
    ) -> Session:
        """Creates a session and opens it on this server.

        ``model`` is a catalog or ``provider/model`` identifier, or a
        :data:`~ag_harness.protocol.ModelChoice` such as ``{"role":
        "smart"}``. Runs answer in plain text, or with JSON matching
        ``schema``. The session lives in the server's memory unless
        ``store`` names a SQLite file. ``tools`` are offered to the model
        after the server's own.
        """
        params: protocol.SessionCreateParams = {
            "model": model_choice(model),
            "output": output_choice(schema) or {"type": "text"},
        }
        if system_prompt is not None:
            params["system_prompt"] = system_prompt
        if session is not None:
            params["session"] = session
        if store is not None:
            params["store"] = store_choice(store)

        return await self._open("session/create", params, tools)

    async def resume_session(
        self,
        session: str,
        *,
        model: str | protocol.ModelChoice | None = None,
        store: str | os.PathLike[str] | None = None,
        tools: Iterable[Tool] = (),
    ) -> Session:
        """Opens an existing session on this server.

        The model is read from ``store`` when ``model`` is ``None``.
        Sessions do not store their tools, so pass ``tools`` again.
        """
        params: protocol.SessionResumeParams = {"session": session}
        if model is not None:
            params["model"] = model_choice(model)
        if store is not None:
            params["store"] = store_choice(store)

        return await self._open("session/resume", params, tools)

    async def cancel(self, run: str) -> None:
        """Cancels the run ``run``; a finished run is left as it is."""
        params: protocol.RunCancelParams = {"run": run}
        await self.request("run/cancel", params)

    async def close(self) -> None:
        """Shuts the server down, cancelling its runs, and waits for it to exit.

        The connection is closed even when the server answers ``shutdown``
        with an error, which is raised as :class:`HarnessError` afterwards.
        """
        try:
            if self._closed is None:
                try:
                    await self.request("shutdown", {})
                except ServerClosed:
                    pass
        finally:
            self._writer.close()
            await self._listener
            for tasks in self._tasks.values():
                for task in tasks:
                    task.cancel()
            if self._process is not None:
                await self._process.wait()

    async def request(self, method: str, params: Mapping[str, Any]) -> Any:
        """Sends the request ``method`` with ``params`` and returns its result.

        Raises :class:`HarnessError` for an error answer and
        :class:`ServerClosed` when the server stops first.
        """
        if self._closed is not None:
            raise self._closed
        request_id = next(self._ids)
        future: asyncio.Future[Any] = asyncio.get_running_loop().create_future()
        self._pending[request_id] = future
        try:
            try:
                await self._send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
            except ConnectionError as error:
                raise ServerClosed(f"writing to the server failed: {error}") from error
            return await future
        finally:
            del self._pending[request_id]

    def _run_events(self, run: str) -> asyncio.Queue[protocol.RunEvent | ServerClosed]:
        """Returns the queue of ``run``'s events, which the client fills as they arrive.

        Once the server closed, an empty queue holds the closure, so a run
        first read, or read again, after it raises instead of waiting.
        """
        queue = self._events.setdefault(run, asyncio.Queue())
        if self._closed is not None and queue.empty():
            queue.put_nowait(self._closed)

        return queue

    def _forget_run(self, run: str) -> None:
        """Drops the event queue of ``run``, which ended."""
        self._events.pop(run, None)

    async def _open(self, method: str, params: Mapping[str, Any], tools: Iterable[Tool]) -> Session:
        tools = list(tools)
        if tools:
            params = {**params, "tools": [tool.definition for tool in tools]}
        opened: protocol.SessionOpened = await self.request(method, params)
        self._tools[opened["session"]] = {tool.name: tool for tool in tools}

        return Session(self, opened["session"])

    async def _send(self, message: Mapping[str, Any]) -> None:
        line = json.dumps(message, separators=(",", ":")) + "\n"
        async with self._write_lock:
            self._writer.write(line.encode())
            await self._writer.drain()

    async def _listen(self) -> None:
        reason = "the server closed its output"
        try:
            while line := await self._reader.readline():
                if not line.strip():
                    continue
                try:
                    self._receive(line)
                except Exception:
                    # One message of an unexpected shape must not stop the
                    # listener, which every waiter depends on.
                    LOGGER.warning("ignoring a message the client cannot read: %r", line[:200], exc_info=True)
        except (OSError, ValueError) as error:
            reason = f"reading from the server failed: {error}"
        self._closed = ServerClosed(reason)
        for future in self._pending.values():
            if not future.done():
                future.set_exception(self._closed)
        for queue in self._events.values():
            queue.put_nowait(self._closed)

    def _receive(self, line: bytes) -> None:
        try:
            message = json.loads(line)
        except ValueError:
            LOGGER.warning("ignoring a line that is not JSON: %r", line[:200])
            return
        method = message.get("method") if isinstance(message, dict) else None
        if method == "run/event":
            self._event(message["params"]["event"])
        elif method in (APPROVAL_METHOD, TOOL_METHOD):
            self._spawn_answer(message)
        elif isinstance(message, dict) and message.get("id") in self._pending:
            future = self._pending[message["id"]]
            if future.done():
                # Its caller was cancelled and stopped waiting for it.
                return
            if "error" in message:
                future.set_exception(HarnessError(message["error"]))
            else:
                future.set_result(message.get("result"))
        elif isinstance(message, dict) and "error" in message:
            LOGGER.warning("the server reported an error: %s", message["error"].get("message"))
        else:
            LOGGER.debug("ignoring an unexpected message: %r", message)

    def _event(self, event: protocol.RunEvent) -> None:
        self._run_events(event["run"]).put_nowait(event)
        if event["kind"]["type"] == "completed":
            # The run no longer waits for answers; its pending calls are moot.
            for task in self._tasks.pop(event["run"], set()):
                task.cancel()

    def _spawn_answer(self, request: dict[str, Any]) -> None:
        params = request["params"]
        run = params["request"].get("run") if request["method"] == APPROVAL_METHOD else params["call"]["run"]
        task = asyncio.create_task(self._answer(request))
        tasks = self._tasks.setdefault(run, set())
        tasks.add(task)
        task.add_done_callback(tasks.discard)

    async def _answer(self, request: dict[str, Any]) -> None:
        params = request["params"]
        reply: dict[str, Any] = {"jsonrpc": "2.0", "id": request["id"]}
        try:
            if request["method"] == APPROVAL_METHOD:
                reply["result"] = await self._decide(params)
            else:
                reply["result"] = await self._call_tool(params)
        except Exception as error:
            reply["error"] = {"code": SERVER_ERROR, "message": str(error) or type(error).__name__}
        try:
            await self._send(reply)
        except ConnectionError:
            LOGGER.debug("the server stopped before the answer to %s", request["id"])

    async def _decide(self, params: protocol.ApprovalParams) -> protocol.ApprovalDecision:
        if self._approve is None:
            return deny("this client approves no tool calls")
        decision = self._approve(params)
        if inspect.isawaitable(decision):
            decision = await decision

        return decision

    async def _call_tool(self, params: protocol.ToolCallParams) -> protocol.ClientToolResult:
        call = params["call"]
        tool = self._tools.get(params["session"], {}).get(call["tool"])
        if tool is None:
            raise ToolFailed(f"this client has no tool `{call['tool']}`")

        return await tool.run(call["arguments"])


class Session:
    """A session open on a :class:`Client`'s server."""

    def __init__(self, client: Client, session_id: str) -> None:
        self.client = client
        self.id = session_id

    def __repr__(self) -> str:
        return f"Session({self.id!r})"

    def run(
        self,
        input: str,
        *,
        instructions: str | None = None,
        schema: Mapping[str, Any] | None = None,
        limits: protocol.LimitsChoice | None = None,
        max_output_tokens: int | None = None,
    ) -> Run:
        """Returns a run of ``input``, which starts when first iterated or awaited.

        ``instructions`` apply to this run only, and ``schema`` replaces the
        session's output form with JSON matching it. ``limits`` bound what
        the run may spend, and ``max_output_tokens`` each model request.
        """
        params: protocol.RunStartParams = {"session": self.id, "input": input}
        if instructions is not None:
            params["instructions"] = instructions
        if (output := output_choice(schema)) is not None:
            params["output"] = output
        if limits is not None:
            params["limits"] = limits
        if max_output_tokens is not None:
            params["generation"] = {"max_output_tokens": max_output_tokens}

        return Run(self.client, params)

    async def transcript(self, turns: protocol.TurnRange | None = None) -> list[protocol.TurnRecord]:
        """Returns the session's settled turns, oldest first, or those ``turns`` selects."""
        params: protocol.SessionTranscriptParams = {"session": self.id}
        if turns is not None:
            params["range"] = turns
        transcript: protocol.Transcript = await self.client.request("session/transcript", params)

        return transcript["turns"]

    async def usage(self) -> protocol.SessionUsage:
        """Returns the summed tokens and cost of the session's settled turns."""
        params: protocol.SessionParams = {"session": self.id}

        return await self.client.request("session/usage", params)


class Run:
    """One run of a session: an async iterator of its events.

    Iterating starts the run and yields each ``run/event`` until the
    ``completed`` one, its last; :meth:`result` waits for the end and
    returns the output. Tasks reading one run at once share its events,
    each event reaching one of them, and all of them stop at its end.
    """

    def __init__(self, client: Client, params: protocol.RunStartParams) -> None:
        self.client = client
        self.completed: protocol.RunEventKindCompleted | None = None
        """The run's ``completed`` event, once iteration reached it."""
        self.id: str | None = None
        """The run's identifier, once it started."""
        self.output: protocol.RunOutput | None = None
        """The run's validated output, once its output item completed."""
        self._params = params
        self._read_lock = asyncio.Lock()
        self._start_lock = asyncio.Lock()

    def __repr__(self) -> str:
        return f"Run({self.id!r})"

    async def start(self) -> str:
        """Starts the run, unless it started already, and returns its identifier."""
        async with self._start_lock:
            if self.id is None:
                started: protocol.RunStarted = await self.client.request("run/start", self._params)
                self.id = started["run"]

        return self.id

    def __aiter__(self) -> AsyncIterator[protocol.RunEvent]:
        return self

    async def __anext__(self) -> protocol.RunEvent:
        # One reader at a time, so a task that waited while another read
        # ``completed`` stops here instead of waiting on a forgotten queue.
        async with self._read_lock:
            if self.completed is not None:
                raise StopAsyncIteration
            run = await self.start()
            event = await self.client._run_events(run).get()
            if isinstance(event, ServerClosed):
                raise event
            kind = event["kind"]
            if kind["type"] == "item_completed" and kind["item"]["type"] == "output":
                self.output = kind["item"]["output"]
            elif kind["type"] == "completed":
                self.completed = kind
                self.client._forget_run(run)

            return event

    def __await__(self) -> Any:
        return self.result().__await__()

    async def result(self) -> Any:
        """Waits for the run to end and returns its output's value: the
        answer text, or the JSON value matching the output schema.

        Raises :class:`RunFailed` when the run failed or was cancelled.
        """
        async for _ in self:
            # Iterating records the output and the `completed` event.
            pass
        assert self.completed is not None
        if (failure := self.completed.get("error")) is not None:
            raise RunFailed(failure)

        return None if self.output is None else self.output["value"]

    async def cancel(self) -> None:
        """Cancels the run once it started; iteration then ends with its
        ``completed`` event. A run that has not started is left unstarted.
        """
        if self.id is not None:
            await self.client.cancel(self.id)


def model_choice(model: str | protocol.ModelChoice) -> protocol.ModelChoice:
    """Returns ``model`` as a model choice, a string as an identifier."""
    return {"id": model} if isinstance(model, str) else model


def output_choice(schema: Mapping[str, Any] | None) -> protocol.OutputChoice | None:
    """Returns JSON output matching ``schema``, or ``None`` without one."""
    return None if schema is None else {"type": "json", "schema": dict(schema)}


def store_choice(store: str | os.PathLike[str]) -> protocol.StoreChoice:
    """Returns the SQLite store at the path ``store``."""
    return {"type": "sqlite", "path": os.fspath(store)}
