"""The records every peer in the cast reads and writes.

Nothing in Geese is a call past a service peer's own MCP hop. Each step is a
signed record in the repo of the peer that took it, pointing at the exact
records it acted on:

    Ask               the user's words                     the user's repo
    Tool              one tool a service offers            that service peer's repo
    InferenceRequest  the concierge asks a model           the concierge's repo
    InferenceResult   the model's proposal                 the model peer's repo
    Call              one tool call the concierge makes    the concierge's repo
    Result            what the service answered            that service peer's repo

A Call names the proposal that led to it, the proposal names the request it
answers, and the request names the user's Ask. `geese.custody` walks that
chain back.

The type names are the same in every install. Who signed a record is the
operator's own DID; what kind of record it is belongs to the project.
"""

import json
from typing import Annotated, Any, Literal

from fastatp import Lexicon, dagcbor, datamodel
from fastatp.cid import CID
from fastatp.lex.types import AtUri, Cid, Datetime, MaxGraphemes, MaxLength
from pydantic import AfterValidator, BaseModel, Field, model_validator

#: The namespace of every Geese record type. It is a name, never an address:
#: no peer looks it up. Every record carries it in its bytes and so in its
#: hash, which makes it fixed from the first release anyone runs for real.
NAMESPACE = "here.geese"

#: The most JSON one field carries, in UTF-8 bytes. A record is one block in a
#: repo and a peer holds it in memory, so anything larger is not a record.
JSON_MAX = 256 * 1024


def _not_json(constant: str) -> Any:
    # Python reads NaN and Infinity; JSON has neither, and another peer's
    # parser would refuse the text
    raise ValueError(f"{constant} is not JSON")


def _json_of(kind: type, what: str) -> Any:
    def check(text: str) -> str:
        try:
            value = json.loads(text, parse_constant=_not_json)
        except ValueError as e:
            raise ValueError(f"not JSON: {e}") from None
        if not isinstance(value, kind):
            raise ValueError(f"must be a JSON {what}")
        return text

    return AfterValidator(check)


# A record holds no floats, and a tool's definition, arguments and answer are
# whatever JSON the service and the model make of them: 0.7 included. So that
# JSON travels as text, byte for byte, and its hash covers exactly what the
# service or the model wrote.
#
# It is also why any MCP server works. A Tool carries the server's whole tool
# definition and a Result its whole answer, as given, so a field this code
# has never heard of (one a later MCP revision adds, or a server's own) is
# kept and signed like the rest. Geese lifts out only what it must check.
JsonObject = Annotated[str, MaxLength(JSON_MAX), _json_of(dict, "object")]

ToolName = Annotated[str, MaxLength(256), Field(min_length=1)]
CallId = Annotated[str, MaxLength(128), Field(min_length=1)]
Words = Annotated[str, MaxGraphemes(20_000), Field(min_length=1)]


class Ref(BaseModel):
    """A strong ref: which record, and exactly which version of it.

    The URI says where the record lives; the CID is the hash of its bytes. A
    ref to a record that has since changed no longer matches, so nobody can
    quietly edit a step after another was built on it."""

    uri: AtUri
    cid: Cid

    @property
    def did(self) -> str:
        """The repo the record is in."""
        return self.uri.removeprefix("at://").split("/")[0]

    @property
    def collection(self) -> str:
        return self.uri.removeprefix("at://").split("/")[1]


def cid_of(value: dict[str, Any]) -> str:
    """A record's CID, from its bytes: what a strong ref pins."""
    return CID.for_dag_cbor(dagcbor.encode(datamodel.from_json(value))).encode()


# --- the records, in the order a request writes them -------------------------


class Ask(Lexicon):
    """The user, in the user's own repo: what they want, in their own words.

    Every Call the assistant makes checks back to one of these."""

    nsid = f"{NAMESPACE}.ask"
    text: Words
    created_at: Datetime


class Tool(Lexicon):
    """A service peer, in its own repo: one tool its service offers.

    `definition` is the tool as its MCP server lists it, whole and unchanged:
    its description, its argument schema, and anything else the server says.
    What it says about itself, a "read-only" hint included, is the service's
    claim and not a fact. `name` is lifted out of it, because a Call is
    matched to its tool by name."""

    nsid = f"{NAMESPACE}.tool"
    name: ToolName
    definition: JsonObject  # the server's own tool object, as given
    created_at: Datetime

    @model_validator(mode="after")
    def _definition_is_this_tool(self) -> "Tool":
        listed = json.loads(self.definition)
        if listed.get("name") != self.name:
            raise ValueError("the definition is for another tool than `name` says")
        if not isinstance(listed.get("inputSchema"), dict):
            raise ValueError("the definition has no inputSchema object")
        return self

    @property
    def description(self) -> str | None:
        text = json.loads(self.definition).get("description")
        return text if isinstance(text, str) else None

    @property
    def input_schema(self) -> dict[str, Any]:
        """The JSON Schema of the tool's arguments."""
        schema: dict[str, Any] = json.loads(self.definition)["inputSchema"]
        return schema


class OfferedTool(BaseModel):
    """A Tool as a model is shown it: the record, and what the record says.

    A model peer has no tunnel to a service peer, so it cannot read the Tool
    record itself. The concierge carries the copy, and the ref lets anyone
    who can read both check the copy is true.

    `name` is the name the model is shown, and it is unique in its request:
    a model proposes a tool by name alone, so one name must mean one tool.
    When two services offer a tool of the same name, the concierge shows
    them under two names. The definition keeps the service's own."""

    tool: Ref
    name: ToolName  # as the model is shown it
    definition: JsonObject


class CarriedResult(BaseModel):
    """A Result as a model is shown it, carried for the same reason."""

    result: Ref
    call: Ref
    answer: JsonObject
    is_error: bool = False


class InferenceRequest(Lexicon):
    """The concierge, in its own repo: a question for the model it thinks with.

    The first request of a piece of work carries the user's words and the
    tools on offer. Each later one names the proposal it follows and carries
    the Results that came back, so the whole conversation is the chain of
    requests and proposals, and the model peer reads it from records."""

    nsid = f"{NAMESPACE}.inference.request"
    said: Ref  # the user's Ask, exactly as the user signed it
    words: Words  # what the Ask says, carried for the model
    tools: list[OfferedTool] = Field(default_factory=list)
    after: Ref | None = None  # the proposal this follows; None on the first request
    results: list[CarriedResult] = Field(default_factory=list)
    created_at: Datetime

    @model_validator(mode="after")
    def _results_follow_a_proposal(self) -> "InferenceRequest":
        if self.results and self.after is None:
            raise ValueError("results answer a proposal's calls: name it in `after`")
        names = [offered.name for offered in self.tools]
        if len(names) != len(set(names)):
            raise ValueError("two tools are offered under one name")
        return self

    def offered(self, name: str) -> OfferedTool | None:
        """The tool the model was shown under this name."""
        return next((offered for offered in self.tools if offered.name == name), None)


class ProposedCall(BaseModel):
    """One tool call a model proposes. A proposal, and nothing more: no
    service acts on it. The concierge checks it and commits a Call of its own."""

    id: CallId  # the model's own name for this call, unique in its proposal
    name: ToolName  # the tool, by the name the model was shown
    arguments: JsonObject


class InferenceResult(Lexicon):
    """A model peer, in its own repo: the model's proposal for one request."""

    nsid = f"{NAMESPACE}.inference.result"
    request: Ref
    model: Annotated[str, MaxGraphemes(200), Field(min_length=1)]  # what answered
    text: Annotated[str, MaxGraphemes(100_000)] | None = None  # what it says to the user
    calls: list[ProposedCall] = Field(default_factory=list)
    finish: Literal["stop", "calls", "length", "error"] = "stop"
    created_at: Datetime

    @model_validator(mode="after")
    def _call_ids_are_unique(self) -> "InferenceResult":
        ids = [call.id for call in self.calls]
        if len(ids) != len(set(ids)):
            raise ValueError("two proposed calls share an id")
        # a proposal that stopped, ran out of room or failed proposes nothing
        if bool(self.calls) != (self.finish == "calls"):
            raise ValueError('`finish` is "calls" when, and only when, calls are proposed')
        return self

    def proposed(self, call_id: str) -> ProposedCall | None:
        return next((call for call in self.calls if call.id == call_id), None)


class Call(Lexicon):
    """The concierge, in its own repo: one tool call, for one service peer.

    It names the proposal it came from and which of the proposal's calls it
    is, and it pins the exact Tool record it is for. `name` is the tool's own
    name, the one its service knows it by. The arguments are the proposal's,
    unchanged."""

    nsid = f"{NAMESPACE}.call"
    proposal: Ref
    id: CallId  # which of the proposal's calls this is
    tool: Ref  # the service peer's Tool record
    name: ToolName
    arguments: JsonObject
    created_at: Datetime


class Result(Lexicon):
    """A service peer, in its own repo: what its service answered to one Call.

    `answer` is the MCP server's result as it was given, whole and unchanged.
    A tool that failed is a Result too, so every Call ends in a record;
    `is_error` is lifted out of the answer so a reader need not parse it."""

    nsid = f"{NAMESPACE}.result"
    call: Ref
    answer: JsonObject  # the server's own tool result, as given
    is_error: bool = False
    created_at: Datetime

    @model_validator(mode="after")
    def _is_error_is_the_answers(self) -> "Result":
        given = json.loads(self.answer)
        if not isinstance(given.get("content"), list):
            raise ValueError("the answer has no content list")
        said = given.get("isError", False)
        if not isinstance(said, bool):
            raise ValueError("the answer's isError is not true or false")
        if said != self.is_error:
            raise ValueError("`is_error` is not what the answer says")
        return self


RECORDS: tuple[type[Lexicon], ...] = (Ask, Tool, InferenceRequest, InferenceResult, Call, Result)
