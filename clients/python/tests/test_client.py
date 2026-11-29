"""Client behavior against an in-memory server: requests and their answers,
run events, the server's tool and approval requests, and shutdown.
"""

from __future__ import annotations

import asyncio
import json
import os
import stat
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

from ag_harness import (
    Client,
    HarnessError,
    RunFailed,
    ServerClosed,
    Tool,
    UnsupportedProtocol,
    allow,
    allow_with,
    deny,
    tool,
)

from .support import TIMEOUT, FakeServer, completed, output


@tool
def lookup(key: str) -> str:
    """Returns the value stored under `key`."""
    if key != "a":
        raise KeyError(key)
    return "value-of-a"


@tool
async def store(key: str, value: str) -> dict[str, str]:
    """Stores `value` under `key`."""
    return {key: value}


def waiting_tool() -> tuple[Tool, asyncio.Event]:
    """Returns a tool that waits until it is cancelled, and the event it sets then."""
    cancelled = asyncio.Event()

    @tool
    async def wait_forever() -> str:
        """Never returns."""
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            cancelled.set()
            raise
        return "unreachable"

    return wait_forever, cancelled


class SessionTest(unittest.IsolatedAsyncioTestCase):
    async def test_create_session_sends_the_options_and_tools(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()
        schema = {"type": "object", "properties": {"answer": {"type": "string"}}}

        # Act
        opening = asyncio.create_task(
            client.create_session(
                "openai/gpt-6-luna",
                schema=schema,
                system_prompt="Be brief.",
                session="s",
                store=Path("harness.db"),
                tools=[lookup, store],
            )
        )
        request = await server.answer("session/create", {"session": "s"})
        session = await opening
        plain = asyncio.create_task(client.create_session({"role": "smart"}))
        plain_request = await server.answer("session/create", {"session": "generated"})
        generated = await plain
        await server.shut_down(client)

        # Assert
        self.assertEqual(request["jsonrpc"], "2.0")
        self.assertEqual(
            request["params"],
            {
                "model": {"id": "openai/gpt-6-luna"},
                "output": {"type": "json", "schema": schema},
                "system_prompt": "Be brief.",
                "session": "s",
                "store": {"type": "sqlite", "path": "harness.db"},
                "tools": [lookup.definition, store.definition],
            },
        )
        self.assertEqual(session.id, "s")
        self.assertEqual(repr(session), "Session('s')")
        self.assertEqual(plain_request["params"], {"model": {"role": "smart"}, "output": {"type": "text"}})
        self.assertEqual(generated.id, "generated")

    async def test_resume_session_sends_the_model_store_and_tools_it_is_given(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()

        # Act
        resuming = asyncio.create_task(
            client.resume_session("s", model="local/model", store="harness.db", tools=[lookup])
        )
        request = await server.answer("session/resume", {"session": "s"})
        session = await resuming
        bare = asyncio.create_task(client.resume_session("t"))
        bare_request = await server.answer("session/resume", {"session": "t"})
        await bare
        await server.shut_down(client)

        # Assert
        self.assertEqual(
            request["params"],
            {
                "session": "s",
                "model": {"id": "local/model"},
                "store": {"type": "sqlite", "path": "harness.db"},
                "tools": [lookup.definition],
            },
        )
        self.assertEqual(session.id, "s")
        self.assertEqual(bare_request["params"], {"session": "t"})

    async def test_transcript_and_usage_return_the_results(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()
        opening = asyncio.create_task(client.create_session("m"))
        await server.answer("session/create", {"session": "s"})
        session = await opening
        usage = {"turns": 1}

        # Act
        everything = asyncio.create_task(session.transcript())
        everything_request = await server.answer("session/transcript", {"turns": [{"turn": 0}]})
        last = asyncio.create_task(session.transcript({"type": "last", "count": 1}))
        last_request = await server.answer("session/transcript", {"turns": []})
        summed = asyncio.create_task(session.usage())
        usage_request = await server.answer("session/usage", usage)
        await server.shut_down(client)

        # Assert
        self.assertEqual(await everything, [{"turn": 0}])
        self.assertEqual(everything_request["params"], {"session": "s"})
        self.assertEqual(await last, [])
        self.assertEqual(last_request["params"], {"session": "s", "range": {"type": "last", "count": 1}})
        self.assertEqual(await summed, usage)
        self.assertEqual(usage_request["params"], {"session": "s"})

    async def test_error_answers_raise_harness_errors(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()
        classified = {
            "code": -32000,
            "message": "session `s` is not open",
            "data": {"kind": "not_found", "retryable": False},
        }
        retryable = {"code": -32000, "message": "busy", "data": {"kind": "rate_limited", "retryable": True}}

        # Act
        failures = []
        for error in (classified, retryable, {"code": -32602, "message": "invalid params"}):
            cancelling = asyncio.create_task(client.cancel("r"))
            await server.fail("run/cancel", error)
            with self.assertRaises(HarnessError) as raised:
                await cancelling
            failures.append(raised.exception)
        await server.shut_down(client)

        # Assert
        self.assertEqual(str(failures[0]), "session `s` is not open")
        self.assertEqual((failures[0].code, failures[0].kind, failures[0].retryable), (-32000, "not_found", False))
        self.assertTrue(failures[1].retryable)
        self.assertEqual((failures[2].code, failures[2].kind, failures[2].retryable), (-32602, None, False))


class RunTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self) -> None:
        self.server = FakeServer()
        self.client = self.server.client()
        opening = asyncio.create_task(self.client.create_session("m", tools=[lookup]))
        await self.server.answer("session/create", {"session": "s"})
        self.session = await opening

    async def asyncTearDown(self) -> None:
        await self.server.shut_down(self.client)

    async def test_a_run_yields_its_events_through_completed_and_returns_its_output(self) -> None:
        # Arrange
        run = self.session.run(
            "Hello",
            instructions="Answer in one word.",
            schema={"type": "object"},
            limits={"max_model_requests": 2},
            max_output_tokens=64,
        )

        # Act
        events = []
        iterating = asyncio.create_task(self._collect(run, events))
        request = await self.server.answer("run/start", {"run": "r"})
        self.server.event("r", {"type": "started", "session": "s", "turn": 0})
        self.server.event("r", output({"answer": "hi"}, "json"), seq=1)
        self.server.event("r", completed(), seq=2)
        await asyncio.wait_for(iterating, TIMEOUT)
        value = await run.result()

        # Assert
        self.assertEqual(
            request["params"],
            {
                "session": "s",
                "input": "Hello",
                "instructions": "Answer in one word.",
                "output": {"type": "json", "schema": {"type": "object"}},
                "limits": {"max_model_requests": 2},
                "generation": {"max_output_tokens": 64},
            },
        )
        self.assertEqual([event["kind"]["type"] for event in events], ["started", "item_completed", "completed"])
        self.assertEqual(value, {"answer": "hi"})
        self.assertEqual(run.id, "r")
        self.assertEqual(repr(run), "Run('r')")
        self.assertEqual(run.completed, completed())

    async def test_awaiting_a_run_returns_its_output_or_raises_its_failure(self) -> None:
        # Arrange
        answered = self.session.run("Hello")
        failed = self.session.run("Fail")
        silent = self.session.run("Nothing")
        failure = {"kind": "cancelled", "message": "the run was cancelled", "retryable": False}

        # Act
        answering = asyncio.create_task(answered.result())
        request = await self.server.answer("run/start", {"run": "r1"})
        self.server.event("r1", {"type": "item_completed", "id": 0, "item": {"type": "message", "text": "x"}})
        self.server.event("r1", output("hi"), seq=1)
        self.server.event("r1", completed(), seq=2)
        failing = asyncio.create_task(self._await(failed))
        await self.server.answer("run/start", {"run": "r2"})
        self.server.event("r2", completed(failure))
        silencing = asyncio.create_task(self._await(silent))
        await self.server.answer("run/start", {"run": "r3"})
        self.server.event("r3", completed())

        # Assert
        self.assertEqual(request["params"], {"session": "s", "input": "Hello"})
        self.assertEqual(await answering, "hi")
        with self.assertRaises(RunFailed) as raised:
            await failing
        self.assertEqual(raised.exception.kind, "cancelled")
        self.assertEqual(str(raised.exception), "the run was cancelled")
        self.assertIsNone(await silencing)

    async def test_tasks_reading_one_run_at_once_share_its_events_and_all_end(self) -> None:
        # Arrange
        run = self.session.run("Hello")
        events = []

        # Act
        iterating = asyncio.create_task(self._collect(run, events))
        answering = asyncio.create_task(run.result())
        again = asyncio.create_task(run.result())
        await self.server.answer("run/start", {"run": "r"})
        # Fewer events than readers, so some reader is still waiting when
        # another one reads ``completed``.
        self.server.event("r", output("hi"))
        self.server.event("r", completed(), seq=1)
        done = await asyncio.wait_for(asyncio.gather(iterating, answering, again), TIMEOUT)

        # Assert
        self.assertEqual(done[1:], ["hi", "hi"])
        self.assertLessEqual(len(events), 2)
        self.assertEqual(run.completed, completed())

    async def test_cancel_stops_a_started_run_and_leaves_an_unstarted_one(self) -> None:
        # Arrange
        run = self.session.run("Wait")
        unstarted = self.session.run("Never")

        # Act
        await unstarted.cancel()
        starting = asyncio.create_task(run.start())
        await self.server.answer("run/start", {"run": "r"})
        run_id = await starting
        again = await run.start()
        cancelling = asyncio.create_task(run.cancel())
        request = await self.server.answer("run/cancel", {})
        await cancelling

        # Assert
        self.assertEqual(run_id, "r")
        self.assertEqual(again, "r")
        self.assertEqual(request["params"], {"run": "r"})
        self.assertIsNone(unstarted.id)
        self.assertTrue(self.server.idle(), "an unstarted run sends nothing")

    async def _collect(self, run, events) -> None:
        async for event in run:
            events.append(event)

    async def _await(self, run):
        return await run


class ServerRequestTest(unittest.IsolatedAsyncioTestCase):
    async def test_tool_calls_run_the_sessions_tools(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()
        opening = asyncio.create_task(client.create_session("m", tools=[lookup, store]))
        await server.answer("session/create", {"session": "s"})
        await opening
        calls = [
            ("lookup", {"key": "a"}),
            ("lookup", {"key": "b"}),
            ("store", {"key": "k", "value": "v"}),
            ("missing", {}),
            ("lookup", ["a"]),
        ]

        # Act
        answers = []
        for index, (name, arguments) in enumerate(calls):
            params = {"call": {"arguments": arguments, "call_id": "c", "run": "r", "tool": name}, "session": "s"}
            server.server_request(f"tool-{index}", "tool/call", params)
            answers.append(await server.receive())
        unknown_session = {"call": {"arguments": {}, "call_id": "c", "run": "r", "tool": "lookup"}, "session": "t"}
        server.server_request("tool-9", "tool/call", unknown_session)
        answers.append(await server.receive())
        await server.shut_down(client)

        # Assert
        self.assertEqual([answer["id"] for answer in answers], [*(f"tool-{i}" for i in range(5)), "tool-9"])
        self.assertEqual(answers[0]["result"], {"content": "value-of-a"})
        self.assertEqual(answers[1]["error"], {"code": -32000, "message": "KeyError: 'b'"})
        self.assertEqual(answers[2]["result"], {"content": '{"k": "v"}'})
        self.assertEqual(answers[3]["error"], {"code": -32000, "message": "this client has no tool `missing`"})
        self.assertEqual(answers[4]["error"], {"code": -32000, "message": "the arguments must be a JSON object"})
        self.assertEqual(answers[5]["error"], {"code": -32000, "message": "this client has no tool `lookup`"})

    async def test_approvals_ask_the_approver_or_are_denied_without_one(self) -> None:
        # Arrange
        decisions = iter([allow(), allow_with({"path": "b.txt"})])

        async def decide_later(params):
            await asyncio.sleep(0)
            return deny(f"no {params['request']['tool']}")

        def broken(_params):
            raise RuntimeError("the user went away")

        def silent(_params):
            raise RuntimeError()

        approvers = [None, lambda _params: next(decisions), lambda _params: next(decisions), decide_later, broken, silent]
        params = {"request": {"arguments": {}, "call_id": "c", "effects": "writes", "run": "r", "tool": "write"}, "session": "s"}

        # Act
        answers = []
        for approver in approvers:
            server = FakeServer()
            client = server.client(approve=approver)
            server.server_request("approval-0", "approval/decide", params)
            answers.append(await server.receive())
            await server.shut_down(client)

        # Assert
        self.assertEqual(answers[0]["result"], {"decision": "deny", "feedback": "this client approves no tool calls"})
        self.assertEqual(answers[1]["result"], {"decision": "allow"})
        self.assertEqual(answers[2]["result"], {"decision": "allow_with", "arguments": {"path": "b.txt"}})
        self.assertEqual(answers[3]["result"], {"decision": "deny", "feedback": "no write"})
        self.assertEqual(answers[4]["error"], {"code": -32000, "message": "the user went away"})
        self.assertEqual(answers[5]["error"], {"code": -32000, "message": "RuntimeError"})

    async def test_a_completed_run_cancels_its_pending_tool_calls(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()
        wait_forever, cancelled = waiting_tool()
        opening = asyncio.create_task(client.create_session("m", tools=[wait_forever]))
        await server.answer("session/create", {"session": "s"})
        await opening
        params = {"call": {"arguments": {}, "call_id": "c", "run": "r", "tool": "wait_forever"}, "session": "s"}

        # Act
        server.server_request("tool-0", "tool/call", params)
        await asyncio.sleep(0.05)
        server.event("r", completed())
        await asyncio.wait_for(cancelled.wait(), TIMEOUT)
        await asyncio.sleep(0.05)
        idle = server.idle()
        await server.shut_down(client)

        # Assert
        self.assertTrue(cancelled.is_set())
        self.assertTrue(idle, "a cancelled tool call is never answered")

    async def test_close_cancels_pending_answers(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()
        wait_forever, cancelled = waiting_tool()
        opening = asyncio.create_task(client.create_session("m", tools=[wait_forever]))
        await server.answer("session/create", {"session": "s"})
        await opening
        params = {"call": {"arguments": {}, "call_id": "c", "run": "r", "tool": "wait_forever"}, "session": "s"}
        server.server_request("tool-0", "tool/call", params)
        await asyncio.sleep(0.05)

        # Act
        await server.shut_down(client)
        await asyncio.wait_for(cancelled.wait(), TIMEOUT)

        # Assert
        self.assertTrue(server.closed)
        self.assertTrue(cancelled.is_set())
        self.assertTrue(server.idle())

    async def test_an_answer_the_server_cannot_read_is_dropped(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()
        server.broken = True
        params = {"request": {"arguments": {}, "call_id": "c", "effects": "writes", "run": None, "tool": "write"}, "session": "s"}

        # Act
        with self.assertLogs("ag_harness", level="DEBUG") as logs:
            server.server_request("approval-0", "approval/decide", params)
            await server.receive()
        server.broken = False
        await server.shut_down(client)

        # Assert
        self.assertIn("stopped before the answer to approval-0", "\n".join(logs.output))
        self.assertTrue(server.closed)


class ConnectionTest(unittest.IsolatedAsyncioTestCase):
    async def test_unreadable_and_unexpected_lines_are_ignored(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()

        # Act
        with self.assertLogs("ag_harness", level="DEBUG") as logs:
            server.send_line("not json\n")
            server.send_line("\n")
            server.send_line("[1]\n")
            server.send({"jsonrpc": "2.0", "id": None, "error": {"code": -32602, "message": "bad answer"}})
            server.send({"jsonrpc": "2.0", "id": 99, "result": {}})
            server.send({"jsonrpc": "2.0", "method": "run/event", "params": {}})
            server.send({"jsonrpc": "2.0", "id": None, "error": "not an object"})
            opening = asyncio.create_task(client.create_session("m"))
            await server.answer("session/create", {"session": "s"})
            session = await asyncio.wait_for(opening, TIMEOUT)
        await server.shut_down(client)

        # Assert
        self.assertEqual(session.id, "s")
        output = "\n".join(logs.output)
        self.assertEqual(output.count("cannot read"), 2, output)
        self.assertIn("not JSON", output)
        self.assertIn("bad answer", output)
        self.assertIn("unexpected message: [1]", output)
        self.assertIn("unexpected message: {'jsonrpc': '2.0', 'id': 99", output)

    async def test_a_closed_server_fails_waiting_requests_runs_and_later_requests(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()
        opening = asyncio.create_task(client.create_session("m"))
        await server.answer("session/create", {"session": "s"})
        session = await opening
        run = session.run("Hello")
        starting = asyncio.create_task(run.start())
        await server.answer("run/start", {"run": "r"})
        await starting
        waiting = asyncio.create_task(run.result())
        usage = asyncio.create_task(session.usage())
        await server.receive()

        # Act
        server.end()

        # Assert
        with self.assertRaises(ServerClosed):
            await usage
        with self.assertRaisesRegex(ServerClosed, "closed its output"):
            await waiting
        with self.assertRaises(ServerClosed):
            await session.usage()
        await client.close()
        self.assertTrue(server.closed)

    async def test_a_run_read_after_the_server_closed_raises(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()
        opening = asyncio.create_task(client.create_session("m"))
        await server.answer("session/create", {"session": "s"})
        session = await opening
        run = session.run("Hello")
        starting = asyncio.create_task(run.start())
        request = await server.receive()

        # Act
        server.send({"jsonrpc": "2.0", "id": request["id"], "result": {"run": "r"}})
        server.end()

        # Assert
        with self.assertRaises(ServerClosed):
            await asyncio.wait_for(run.result(), TIMEOUT)
        with self.assertRaises(ServerClosed):
            await asyncio.wait_for(anext(run), TIMEOUT)
        await starting
        await client.close()

    async def test_an_answer_to_a_cancelled_request_is_dropped(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()
        usage = asyncio.create_task(client.request("session/usage", {"session": "s"}))
        request = await server.receive()

        # Act
        server.send({"jsonrpc": "2.0", "id": request["id"], "result": {}})
        usage.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await usage
        opening = asyncio.create_task(client.create_session("m"))
        await server.answer("session/create", {"session": "s"})
        session = await asyncio.wait_for(opening, TIMEOUT)
        await server.shut_down(client)

        # Assert
        self.assertEqual(session.id, "s")

    async def test_close_finishes_when_the_server_stops_before_answering(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()

        # Act
        closing = asyncio.create_task(client.close())
        request = await server.receive()
        server.end()
        await asyncio.wait_for(closing, TIMEOUT)

        # Assert
        self.assertEqual(request["method"], "shutdown")
        self.assertTrue(server.closed)

    async def test_a_failed_write_raises_server_closed_and_close_still_cleans_up(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()
        wait_forever, cancelled = waiting_tool()
        opening = asyncio.create_task(client.create_session("m", tools=[wait_forever]))
        await server.answer("session/create", {"session": "s"})
        await opening
        params = {"call": {"arguments": {}, "call_id": "c", "run": "r", "tool": "wait_forever"}, "session": "s"}
        server.server_request("tool-0", "tool/call", params)
        await asyncio.sleep(0.05)
        server.broken = True

        # Act
        with self.assertRaisesRegex(ServerClosed, "writing to the server failed: the server stopped reading"):
            await client.cancel("r")
        await server.receive()
        closing = asyncio.create_task(client.close())
        request = await server.receive()
        server.end()
        await asyncio.wait_for(closing, TIMEOUT)
        await asyncio.wait_for(cancelled.wait(), TIMEOUT)

        # Assert
        self.assertEqual(request["method"], "shutdown")
        self.assertTrue(server.closed)
        self.assertTrue(cancelled.is_set())

    async def test_close_cleans_up_and_raises_when_shutdown_fails(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()

        # Act
        closing = asyncio.create_task(client.close())
        await server.fail("shutdown", {"code": -32_000, "message": "cannot stop"})
        server.end()

        # Assert
        with self.assertRaisesRegex(HarnessError, "cannot stop"):
            await asyncio.wait_for(closing, TIMEOUT)
        self.assertTrue(server.closed)

    async def test_a_failed_read_closes_the_connection(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()

        # Act
        server.reader.set_exception(ConnectionResetError("reset"))
        await asyncio.sleep(0)

        # Assert
        with self.assertRaisesRegex(ServerClosed, "reading from the server failed: reset"):
            await client.cancel("r")
        async with client:
            pass

    async def test_start_runs_the_serve_command_and_close_waits_for_its_exit(self) -> None:
        # Arrange
        with tempfile.TemporaryDirectory() as directory:
            executable = fake_serve_executable(Path(directory), protocol_version=1)

            # Act
            async with await Client.start(
                "--read-dir", ".", executable=executable, env={"FAKE_SERVER": "1"}, cwd=directory
            ) as client:
                await client.cancel("r")

        # Assert
        self.assertIsNotNone(client._process)
        self.assertEqual(client._process.returncode, 0)
        self.assertEqual(client.initialized, initialized(1))

    async def test_start_shuts_the_server_down_when_initialize_fails(self) -> None:
        # Arrange
        with tempfile.TemporaryDirectory() as directory:
            executable = fake_serve_executable(Path(directory), protocol_version=2)

            # Act
            with self.assertRaisesRegex(UnsupportedProtocol, "protocol version 2, this client speaks 1"):
                await Client.start("--read-dir", ".", executable=executable, env={"FAKE_SERVER": "1"}, cwd=directory)

            # Assert
            self.assertTrue((Path(directory) / "shutdown").exists(), "the server is asked to shut down")

    async def test_a_cancelled_start_kills_a_server_that_never_initializes(self) -> None:
        # Arrange
        with tempfile.TemporaryDirectory() as directory:
            executable = fake_serve_executable(Path(directory), protocol_version=None)

            # Act
            with self.assertRaises(TimeoutError):
                await asyncio.wait_for(
                    Client.start("--read-dir", ".", executable=executable, env={"FAKE_SERVER": "1"}, cwd=directory),
                    0.5,
                )

            # Assert
            pid = int((Path(directory) / "pid").read_text())
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)


class InitializeTest(unittest.IsolatedAsyncioTestCase):
    async def test_initialize_returns_and_keeps_the_servers_answer(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()

        # Act
        initializing = asyncio.create_task(client.initialize())
        request = await server.answer("initialize", initialized(1))
        answer = await asyncio.wait_for(initializing, TIMEOUT)

        # Assert
        self.assertEqual(request["params"], {})
        self.assertEqual(answer, initialized(1))
        self.assertEqual(client.initialized, initialized(1))
        await server.shut_down(client)

    async def test_initialize_rejects_another_protocol_version(self) -> None:
        # Arrange
        server = FakeServer()
        client = server.client()

        # Act
        initializing = asyncio.create_task(client.initialize())
        await server.answer("initialize", initialized(2))

        # Assert
        with self.assertRaises(UnsupportedProtocol) as raised:
            await asyncio.wait_for(initializing, TIMEOUT)
        self.assertEqual(raised.exception.initialized, initialized(2))
        self.assertIsNone(client.initialized)
        await server.shut_down(client)


def initialized(protocol_version: int) -> dict[str, object]:
    """Returns an `initialize` answer for `protocol_version`."""
    return {"features": {"tools": ["read"]}, "protocol_version": protocol_version, "server_version": "0.0.0"}


def fake_serve_executable(directory: Path, protocol_version: int | None) -> Path:
    """Writes a fake `ag-harness` to `directory` that checks its `serve`
    arguments, writes its process id to `pid`, answers `initialize` with
    `protocol_version` (never, when it is `None`) and every other request
    with an empty result, and writes `shutdown` and exits after `shutdown`.
    """
    answer = "None" if protocol_version is None else json.dumps(initialized(protocol_version))
    executable = directory / "ag-harness"
    executable.write_text(
        f"#!{sys.executable}\n"
        + textwrap.dedent(
            f"""
            import json, os, sys
            assert sys.argv[1:] == ["serve", "--read-dir", "."], sys.argv
            assert os.environ["FAKE_SERVER"] == "1"
            with open("pid", "w") as pid:
                pid.write(str(os.getpid()))
            for line in sys.stdin:
                request = json.loads(line)
                result = {answer} if request["method"] == "initialize" else {{}}
                if result is None:
                    continue
                print(json.dumps({{"jsonrpc": "2.0", "id": request["id"], "result": result}}), flush=True)
                if request["method"] == "shutdown":
                    open("shutdown", "w").close()
                    break
            """
        )
    )
    executable.chmod(executable.stat().st_mode | stat.S_IXUSR)

    return executable
