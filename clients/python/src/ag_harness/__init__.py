"""Python client of the unstable ``ag-harness serve`` protocol.

Start a server with :meth:`Client.start`, open a session, and iterate a
run's events, or await the run for its output::

    from ag_harness import Client, tool

    @tool
    def lookup(key: str) -> str:
        \"\"\"Returns the value stored under `key`.\"\"\"
        return VALUES[key]

    async with await Client.start() as client:
        session = await client.create_session("openai/gpt-6-luna", tools=[lookup])
        async for event in session.run("What is stored under `a`?"):
            print(event["kind"]["type"])

The wire types live in :mod:`ag_harness.protocol`, generated from the
server's schema.
"""

from . import protocol
from .client import (
    Approver,
    Client,
    HarnessError,
    Run,
    RunFailed,
    ServerClosed,
    UnsupportedProtocol,
    Session,
    allow,
    allow_with,
    deny,
)
from .tools import Tool, tool

__all__ = [
    "Approver",
    "Client",
    "HarnessError",
    "Run",
    "RunFailed",
    "ServerClosed",
    "Session",
    "Tool",
    "UnsupportedProtocol",
    "allow",
    "allow_with",
    "deny",
    "protocol",
    "tool",
]
