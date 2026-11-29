"""Python functions offered to the model as client tools."""

from __future__ import annotations

import asyncio
import inspect
import json
import types
from collections.abc import Callable, Mapping
from typing import (
    Annotated,
    Any,
    Literal,
    NotRequired,
    Required,
    Union,
    get_args,
    get_origin,
    get_type_hints,
    is_typeddict,
)

from . import protocol


class ToolFailed(Exception):
    """A tool call that did not run; the client answers it with an error,
    and the model reads the message and may call the tool again.
    """

SCALARS: dict[Any, str] = {
    str: "string",
    bool: "boolean",
    int: "integer",
    float: "number",
    None: "null",
    type(None): "null",
}
"""JSON Schema type of each scalar annotation."""


class Tool:
    """A function the model may call, with the definition the model sees.

    Create one with :func:`tool` and pass it to
    :meth:`ag_harness.Client.create_session`. The tool stays callable as
    the plain function. The server asks no approval before a call, so the
    function decides itself what it allows.
    """

    def __init__(
        self,
        function: Callable[..., Any],
        *,
        name: str,
        description: str,
        parameters: Mapping[str, Any],
    ) -> None:
        self.function = function
        self.name = name
        self.description = description
        self.parameters = dict(parameters)

    def __call__(self, *args: Any, **kwargs: Any) -> Any:
        return self.function(*args, **kwargs)

    def __repr__(self) -> str:
        return f"Tool({self.name!r})"

    @property
    def definition(self) -> protocol.ClientTool:
        """The definition sent in ``session/create`` and ``session/resume``."""
        return {
            "name": self.name,
            "description": self.description,
            "parameters": self.parameters,
        }

    async def run(self, arguments: object) -> protocol.ClientToolResult:
        """Calls the function with the model's ``arguments`` as keyword arguments.

        A coroutine function is awaited; any other function runs in a worker
        thread, so it may block. A string result is the model's content as
        is, any other result its JSON text.

        Raises:
            ToolFailed: The arguments are not an object, or the function
                raised; the message names why.
        """
        if not isinstance(arguments, dict):
            raise ToolFailed("the arguments must be a JSON object")
        try:
            if inspect.iscoroutinefunction(self.function):
                result = await self.function(**arguments)
            else:
                result = await asyncio.to_thread(self.function, **arguments)
            content = result if isinstance(result, str) else json.dumps(result)
        except Exception as error:
            raise ToolFailed(f"{type(error).__name__}: {error}") from error

        return {"content": content}


def tool(
    function: Callable[..., Any] | None = None,
    /,
    *,
    name: str | None = None,
    description: str | None = None,
    parameters: Mapping[str, Any] | None = None,
) -> Any:
    """Turns a function into a :class:`Tool`, as ``@tool`` or ``@tool(...)``.

    The name defaults to the function's, the description to its docstring,
    and the parameters to a JSON Schema derived from its signature: ``str``,
    ``int``, ``float``, ``bool``, ``None``, ``list``, ``dict``,
    ``Literal``, unions, ``TypedDict`` classes, and ``Annotated[T, "text"]``
    for a parameter's description. A parameter without a default is
    required. Pass ``parameters`` for anything else.
    """

    def wrap(function: Callable[..., Any]) -> Tool:
        tool_name = name if name is not None else function.__name__
        tool_description = description if description is not None else inspect.getdoc(function)
        if not tool_description:
            raise TypeError(f"tool `{tool_name}` needs a description: add a docstring or pass `description`")

        return Tool(
            function,
            name=tool_name,
            description=tool_description,
            parameters=parameters if parameters is not None else parameters_schema(function),
        )

    return wrap if function is None else wrap(function)


def parameters_schema(function: Callable[..., Any]) -> dict[str, Any]:
    """Returns the JSON Schema of ``function``'s keyword arguments."""
    hints = get_type_hints(function, include_extras=True)
    properties: dict[str, Any] = {}
    required: list[str] = []
    for parameter in inspect.signature(function).parameters.values():
        if parameter.kind not in (parameter.POSITIONAL_OR_KEYWORD, parameter.KEYWORD_ONLY):
            raise TypeError(
                f"parameter `{parameter.name}` cannot be passed by name; tools take named arguments only"
            )
        properties[parameter.name] = schema_for(hints.get(parameter.name, Any))
        if parameter.default is parameter.empty:
            required.append(parameter.name)

    return {"type": "object", "properties": properties, "required": required, "additionalProperties": False}


def schema_for(annotation: Any) -> dict[str, Any]:
    """Returns the JSON Schema of values of the type ``annotation``."""
    origin = get_origin(annotation)
    arguments = get_args(annotation)
    if annotation is Any:
        return {}
    if origin in (NotRequired, Required):
        return schema_for(arguments[0])
    if origin is Annotated:
        return annotated_schema(arguments)
    if annotation in SCALARS:
        return {"type": SCALARS[annotation]}
    if origin is Literal:
        return {"enum": list(arguments)}
    if origin in (Union, types.UnionType):
        return {"anyOf": [schema_for(argument) for argument in arguments]}
    if annotation is list or origin is list:
        return {"type": "array", "items": schema_for(arguments[0]) if arguments else {}}
    if annotation is dict or origin is dict:
        values = schema_for(arguments[1]) if arguments else {}
        return {"type": "object", "additionalProperties": values}
    if is_typeddict(annotation):
        return typeddict_schema(annotation)
    raise TypeError(f"cannot describe {annotation!r} as JSON Schema; pass `parameters` instead")


def annotated_schema(arguments: tuple[Any, ...]) -> dict[str, Any]:
    """Returns the JSON Schema of ``Annotated[*arguments]``, described by its
    string metadata."""
    schema = schema_for(arguments[0])
    notes = [note for note in arguments[1:] if isinstance(note, str)]
    if notes:
        schema["description"] = " ".join(notes)
    return schema


def typeddict_schema(annotation: Any) -> dict[str, Any]:
    """Returns the JSON Schema of the ``TypedDict`` class ``annotation``."""
    fields = get_type_hints(annotation, include_extras=True)
    # Under postponed annotations `__required_keys__` misses the
    # `Required` and `NotRequired` markers, which the hints keep.
    required = [
        field
        for field, hint in fields.items()
        if get_origin(hint) is Required
        or (field in annotation.__required_keys__ and get_origin(hint) is not NotRequired)
    ]
    return {
        "type": "object",
        "properties": {field: schema_for(hint) for field, hint in fields.items()},
        "required": required,
        "additionalProperties": False,
    }
