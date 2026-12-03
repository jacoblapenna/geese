"""Walk a Call back to the user's words, and check every step.

A Call names the proposal it came from, the proposal names the request it
answers, and the request names the user's Ask. Each of those is a strong ref:
an address and a hash. `trace` follows them and refuses the chain if any
record is missing, has changed since it was named, is the wrong kind, or
does not say what the step after it claims.

It checks what the records say. It does not decide who may sign what: that
is the capability's job. `Trace` reports whose repo each step is in, so the
caller can hold that against a capability.

`trace` reads from records the caller has already verified. `read` builds
that from a `RepoMirror`, which checks each repo's commit against its
owner's key before it holds anything.
"""

from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from typing import Any, TypeVar

from fastatp import Lexicon, RepoMirror
from fastatp.exceptions import LexiconValidationError

from geese.records import Ask, Call, InferenceRequest, InferenceResult, Ref, Tool, cid_of

#: Verified records by address: uri -> (cid, value).
Records = Mapping[str, tuple[str, dict[str, Any]]]

T = TypeVar("T", bound=Lexicon)


class Broken(Exception):
    """The chain does not hold. The message says which step, and why."""


@dataclass(frozen=True)
class Trace:
    """A Call and everything behind it, each step checked."""

    ask: Ask
    request: InferenceRequest
    proposal: InferenceResult
    tool: Tool
    call: Call
    user: str  # whose repo the Ask is in
    concierge: str  # whose repo the Call is in
    asker: str  # whose repo the inference request is in
    model: str  # whose repo the proposal is in
    service: str  # whose repo the Tool is in

    @property
    def words(self) -> str:
        """What the user said."""
        return self.ask.text


def read(mirrors: Iterable[RepoMirror]) -> dict[str, tuple[str, dict[str, Any]]]:
    """Every record in these verified repos, by address."""
    records: dict[str, tuple[str, dict[str, Any]]] = {}
    for mirror in mirrors:
        for path, cid in mirror.entries.items():
            value = mirror.get_record(*path.split("/", 1))
            if value is not None:
                records[f"at://{mirror.did}/{path}"] = (cid.encode(), value)
    return records


def _follow(records: Records, ref: Ref, kind: type[T], step: str) -> T:
    """The record a ref names, if it is there, unchanged, and of this kind."""
    found = records.get(ref.uri)
    if found is None:
        raise Broken(f"{step}: no record at {ref.uri}")
    cid, value = found
    if cid != ref.cid or cid_of(value) != ref.cid:
        raise Broken(f"{step}: the record at {ref.uri} is not the one that was named")
    if ref.collection != kind.nsid or value.get("$type") != kind.nsid:
        raise Broken(f"{step}: {ref.uri} is not a {kind.nsid}")
    try:
        return kind.from_json_dict(value)
    except LexiconValidationError as e:
        raise Broken(f"{step}: the record at {ref.uri} is not a valid {kind.nsid}: {e}") from None


def trace(call: Ref, records: Records) -> Trace:
    """Walk one Call back to the user's Ask. Raises `Broken` if any step fails."""
    the_call = _follow(records, call, Call, "the call")

    tool = _follow(records, the_call.tool, Tool, "the call's tool")
    if tool.name != the_call.name:
        raise Broken(f"the call is for {the_call.name!r}, but the tool it names is {tool.name!r}")

    proposal = _follow(records, the_call.proposal, InferenceResult, "the call's proposal")
    proposed = proposal.proposed(the_call.id)
    if proposed is None:
        raise Broken(f"the proposal has no call {the_call.id!r}")
    if proposed.name != the_call.name:
        raise Broken(
            f"the proposal's call {the_call.id!r} is for {proposed.name!r}, not {the_call.name!r}"
        )
    if proposed.arguments != the_call.arguments:
        raise Broken(f"the call's arguments are not the ones proposed as {the_call.id!r}")

    request = _follow(records, proposal.request, InferenceRequest, "the proposal's request")
    offered = [o for o in request.tools if o.tool == the_call.tool]
    if not offered:
        raise Broken("the model was never offered the tool this call is for")
    if offered[0].name != tool.name or offered[0].definition != tool.definition:
        raise Broken("the tool the model was shown is not what the tool's record says")

    ask = _follow(records, request.said, Ask, "the request's ask")
    if request.words != ask.text:
        raise Broken("the words the model was given are not the words the user signed")

    return Trace(
        ask=ask,
        request=request,
        proposal=proposal,
        tool=tool,
        call=the_call,
        user=request.said.did,
        concierge=call.did,
        asker=proposal.request.did,
        model=the_call.proposal.did,
        service=the_call.tool.did,
    )
