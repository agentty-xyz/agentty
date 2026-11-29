"""Tool definitions derived from Python functions, and how calls run them."""

from __future__ import annotations

import threading
import unittest
from typing import Annotated, Any, Literal, NotRequired, Optional, Required, TypedDict

from ag_harness import Tool, tool
from ag_harness.tools import ToolFailed, parameters_schema, schema_for


class Point(TypedDict, total=False):
    x: Required[int]
    label: NotRequired[str]


class DefinitionTest(unittest.TestCase):
    def test_a_decorated_function_offers_its_name_docstring_and_signature(self) -> None:
        # Arrange
        @tool
        def search(query: Annotated[str, "Words to find."], limit: int = 10) -> list[str]:
            """Searches the notes.

            Returns matching titles.
            """
            return [query] * limit

        # Act
        definition = search.definition

        # Assert
        self.assertIsInstance(search, Tool)
        self.assertEqual(repr(search), "Tool('search')")
        self.assertEqual(search("a", limit=2), ["a", "a"])
        self.assertEqual(
            definition,
            {
                "name": "search",
                "description": "Searches the notes.\n\nReturns matching titles.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "description": "Words to find."},
                        "limit": {"type": "integer"},
                    },
                    "required": ["query"],
                    "additionalProperties": False,
                },
            },
        )

    def test_explicit_options_replace_the_derived_ones(self) -> None:
        # Arrange
        parameters = {"type": "object", "properties": {"path": {"type": "string"}}}

        # Act
        @tool(name="remove", description="Removes a file.", parameters=parameters)
        def remove_file(**arguments: Any) -> None:
            pass

        # Assert
        self.assertEqual(remove_file.name, "remove")
        self.assertEqual(remove_file.description, "Removes a file.")
        self.assertEqual(remove_file.parameters, parameters)

    def test_unusable_tools_are_rejected(self) -> None:
        # Arrange
        def undocumented(key: str) -> str:
            return key

        def positional(key: str, /) -> str:
            """Positional."""
            return key

        def variadic(*keys: str) -> str:
            """Variadic."""
            return ""

        def opaque(value: complex) -> str:
            """Opaque."""
            return ""

        # Act / Assert
        with self.assertRaisesRegex(TypeError, "needs a description"):
            tool(undocumented)
        with self.assertRaisesRegex(TypeError, "cannot be passed by name"):
            tool(positional)
        with self.assertRaisesRegex(TypeError, "cannot be passed by name"):
            tool(variadic)
        with self.assertRaisesRegex(TypeError, "pass `parameters` instead"):
            tool(opaque)

    def test_types_map_to_json_schema(self) -> None:
        # Arrange
        def everything(
            text: str,
            flag: bool,
            count: int,
            ratio: float,
            nothing: None,
            maybe: Optional[int],
            either: int | str,
            color: Literal["red", "green"],
            names: list[str],
            anything: list,
            scores: dict[str, float],
            mapping: dict,
            point: Point,
            loose,
            noted: Annotated[int, 3],
        ) -> None:
            """Everything."""

        # Act
        schema = parameters_schema(everything)

        # Assert
        self.assertEqual(
            schema["properties"],
            {
                "text": {"type": "string"},
                "flag": {"type": "boolean"},
                "count": {"type": "integer"},
                "ratio": {"type": "number"},
                "nothing": {"type": "null"},
                "maybe": {"anyOf": [{"type": "integer"}, {"type": "null"}]},
                "either": {"anyOf": [{"type": "integer"}, {"type": "string"}]},
                "color": {"enum": ["red", "green"]},
                "names": {"type": "array", "items": {"type": "string"}},
                "anything": {"type": "array", "items": {}},
                "scores": {"type": "object", "additionalProperties": {"type": "number"}},
                "mapping": {"type": "object", "additionalProperties": {}},
                "point": {
                    "type": "object",
                    "properties": {"x": {"type": "integer"}, "label": {"type": "string"}},
                    "required": ["x"],
                    "additionalProperties": False,
                },
                "loose": {},
                "noted": {"type": "integer"},
            },
        )
        self.assertEqual(len(schema["required"]), 15)
        self.assertEqual(schema_for(Any), {})


class RunTest(unittest.IsolatedAsyncioTestCase):
    async def test_sync_tools_run_in_a_worker_thread_and_async_tools_are_awaited(self) -> None:
        # Arrange
        @tool
        def where() -> str:
            """Names the running thread."""
            return threading.current_thread().name

        @tool
        async def add(left: int, right: int) -> int:
            """Adds two numbers."""
            return left + right

        # Act
        thread = await where.run({})
        total = await add.run({"left": 2, "right": 3})

        # Assert
        self.assertIn("content", thread)
        self.assertNotEqual(thread["content"], threading.current_thread().name)
        self.assertEqual(total, {"content": "5"})

    async def test_failures_raise_tool_failed_with_the_reason(self) -> None:
        # Arrange
        @tool
        def unserializable() -> object:
            """Returns something JSON cannot hold."""
            return object()

        @tool
        def needs(key: str) -> str:
            """Needs a key."""
            return key

        # Act
        reasons = []
        for call in (unserializable.run({}), needs.run({}), needs.run("key")):
            with self.assertRaises(ToolFailed) as failed:
                await call
            reasons.append(str(failed.exception))

        # Assert
        self.assertTrue(reasons[0].startswith("TypeError: Object of type object"))
        self.assertTrue(reasons[1].startswith("TypeError:"))
        self.assertEqual(reasons[2], "the arguments must be a JSON object")
