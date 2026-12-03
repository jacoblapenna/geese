"""A cast for tests: four peers with their own keys and signed repos, and one
piece of work written across them the way the real cast will write it."""

import json
from dataclasses import dataclass, field
from datetime import UTC, datetime
from typing import Any

from fastatp import Lexicon, Repo, RepoMirror
from fastatp.crypto import encode_did_key, generate_keypair
from fastatp.lex.types import format_datetime
from fastatp.tid import generate_tid

from geese.custody import read
from geese.records import (
    Ask,
    Call,
    CarriedResult,
    InferenceRequest,
    InferenceResult,
    OfferedTool,
    ProposedCall,
    Ref,
    Result,
    Tool,
)

WORDS = "What time is it in Lisbon?"
ARGUMENTS = '{"timezone": "Europe/Lisbon", "precision": 0.5}'
ANSWER = '{"content": [{"type": "text", "text": "14:02"}], "isError": false}'


def definition(name: str = "get_current_time", **more: Any) -> str:
    """A tool as an MCP server lists it."""
    schema = {"type": "object", "properties": {"timezone": {"type": "string"}}}
    return json.dumps({"name": name, "description": "The time.", "inputSchema": schema, **more})


DEFINITION = definition()


def now() -> str:
    return format_datetime(datetime.now(UTC))


@dataclass
class Peer:
    """One peer: a key of its own and the repo only that key writes."""

    repo: Repo

    @property
    def did(self) -> str:
        return self.repo.did

    @classmethod
    async def boot(cls) -> "Peer":
        key = generate_keypair()
        return cls(await Repo.create(encode_did_key(key.public_key()), key))

    async def write(self, record: Lexicon, rkey: str | None = None) -> Ref:
        rkey = rkey or generate_tid()
        await self.repo.put_record(record.nsid, rkey, record)
        return Ref(uri=f"at://{self.did}/{record.nsid}/{rkey}", cid=record.cid().encode())

    async def mirror(self) -> RepoMirror:
        """This repo as another peer reads it: fetched whole, signature checked."""
        mirror = RepoMirror(self.did)
        await mirror.load_checkpoint(self.repo.export_car())
        return mirror


@dataclass
class Work:
    """One request, start to finish, and the ref to each step."""

    user: Peer
    concierge: Peer
    model: Peer
    service: Peer
    refs: dict[str, Ref] = field(default_factory=dict)

    @property
    def peers(self) -> list[Peer]:
        return [self.user, self.concierge, self.model, self.service]

    async def records(self) -> dict[str, tuple[str, dict[str, Any]]]:
        return read([await peer.mirror() for peer in self.peers])


async def work() -> Work:
    w = Work(await Peer.boot(), await Peer.boot(), await Peer.boot(), await Peer.boot())
    tool = Tool(name="get_current_time", definition=DEFINITION, created_at=now())
    w.refs["tool"] = await w.service.write(tool)
    w.refs["ask"] = await w.user.write(Ask(text=WORDS, created_at=now()))
    w.refs["request"] = await w.concierge.write(
        InferenceRequest(
            said=w.refs["ask"],
            words=WORDS,
            tools=[OfferedTool(tool=w.refs["tool"], name=tool.name, definition=DEFINITION)],
            created_at=now(),
        )
    )
    w.refs["proposal"] = await w.model.write(
        InferenceResult(
            request=w.refs["request"],
            model="stand-in",
            calls=[ProposedCall(id="call-1", name=tool.name, arguments=ARGUMENTS)],
            finish="calls",
            created_at=now(),
        )
    )
    w.refs["call"] = await w.concierge.write(
        Call(
            proposal=w.refs["proposal"],
            id="call-1",
            tool=w.refs["tool"],
            name=tool.name,
            arguments=ARGUMENTS,
            created_at=now(),
        )
    )
    w.refs["result"] = await w.service.write(
        Result(call=w.refs["call"], answer=ANSWER, created_at=now())
    )
    w.refs["followup"] = await w.concierge.write(
        InferenceRequest(
            said=w.refs["ask"],
            words=WORDS,
            tools=[OfferedTool(tool=w.refs["tool"], name=tool.name, definition=DEFINITION)],
            after=w.refs["proposal"],
            results=[CarriedResult(result=w.refs["result"], call=w.refs["call"], answer=ANSWER)],
            created_at=now(),
        )
    )
    # a second round: the model reads the answer and asks for one more call
    w.refs["proposal2"] = await w.model.write(
        InferenceResult(
            request=w.refs["followup"],
            model="stand-in",
            calls=[ProposedCall(id="call-2", name=tool.name, arguments=ARGUMENTS)],
            finish="calls",
            created_at=now(),
        )
    )
    w.refs["call2"] = await w.concierge.write(
        Call(
            proposal=w.refs["proposal2"],
            id="call-2",
            tool=w.refs["tool"],
            name=tool.name,
            arguments=ARGUMENTS,
            created_at=now(),
        )
    )
    return w
