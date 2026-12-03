"""The record shapes: what each accepts, and that each survives a signed repo."""

import pytest
from fastatp import parse_record
from fastatp.exceptions import LexiconValidationError
from fastatp.lexicon import lookup_lexicon
from pydantic import ValidationError

from geese.records import (
    JSON_MAX,
    NAMESPACE,
    RECORDS,
    Ask,
    Call,
    InferenceRequest,
    InferenceResult,
    OfferedTool,
    ProposedCall,
    Ref,
    Result,
    Tool,
    cid_of,
)
from tests.cast import ANSWER, ARGUMENTS, DEFINITION, WORDS, definition, now, work

STEPS = {
    "ask": Ask,
    "tool": Tool,
    "request": InferenceRequest,
    "proposal": InferenceResult,
    "call": Call,
    "result": Result,
    "followup": InferenceRequest,
    "proposal2": InferenceResult,
    "call2": Call,
}


def test_every_type_is_named_in_the_namespace():
    assert NAMESPACE == "here.geese"
    names = [kind.nsid for kind in RECORDS]
    assert len(set(names)) == len(RECORDS)
    for kind in RECORDS:
        assert kind.nsid.startswith(f"{NAMESPACE}.")
        assert lookup_lexicon(kind.nsid) is kind


@pytest.mark.parametrize("kind", RECORDS, ids=lambda kind: kind.nsid)
def test_every_type_writes_its_schema(kind):
    # the schema anyone else would need to read these records, from the class
    schema = kind.to_lexicon_json()
    assert schema["lexicon"] == 1 and schema["id"] == kind.nsid
    assert schema["defs"]["main"]["type"] == "record"


async def test_every_step_round_trips_through_a_signed_repo():
    w = await work()
    records = await w.records()
    assert set(w.refs) == set(STEPS)
    for step, kind in STEPS.items():
        ref = w.refs[step]
        cid, value = records[ref.uri]
        # what a reader holds is what the writer signed, hash and all
        assert cid == ref.cid == cid_of(value)
        record = parse_record(value)
        assert type(record) is kind
        assert record.cid().encode() == ref.cid


async def test_each_record_is_in_its_owners_repo():
    w = await work()
    owner = {
        "ask": w.user,
        "tool": w.service,
        "request": w.concierge,
        "proposal": w.model,
        "call": w.concierge,
        "result": w.service,
        "followup": w.concierge,
        "proposal2": w.model,
        "call2": w.concierge,
    }
    for step, peer in owner.items():
        assert w.refs[step].did == peer.did
    assert len({peer.did for peer in w.peers}) == 4  # four peers, four keys


async def test_json_with_a_fraction_survives_byte_for_byte():
    # a record holds no floats, so arguments travel as text: 0.5 arrives as 0.5
    w = await work()
    records = await w.records()
    call = Call.from_json_dict(records[w.refs["call"].uri][1])
    assert call.arguments == ARGUMENTS and "0.5" in call.arguments


def test_ref_reads_its_own_address():
    ref = Ref(
        uri="at://did:key:z6Mkexample/here.geese.call/3kabc",
        cid=Ask(text="x", created_at=now()).cid().encode(),
    )
    assert ref.did == "did:key:z6Mkexample"
    assert ref.collection == "here.geese.call"


def test_a_ref_needs_a_real_address_and_hash():
    good = Ask(text="x", created_at=now()).cid().encode()
    with pytest.raises(ValidationError):
        Ref(uri="https://example.com/record", cid=good)
    with pytest.raises(ValidationError):
        Ref(uri="at://did:key:z6Mkexample/here.geese.call/3kabc", cid="not-a-hash")


@pytest.mark.parametrize("text", ["", "{not json", "[1, 2]", '"a string"', "7"])
def test_arguments_must_be_a_json_object(text):
    with pytest.raises(ValidationError):
        ProposedCall(id="call-1", name="get_current_time", arguments=text)


@pytest.mark.parametrize("text", ["", "{not json", '{"type": "text"}', "null", "[]"])
def test_an_answer_must_be_a_tool_result(text):
    ref = Ref(
        uri="at://did:key:z6Mkexample/here.geese.call/3kabc",
        cid=Ask(text="x", created_at=now()).cid().encode(),
    )
    with pytest.raises(ValidationError):
        Result(call=ref, answer=text, created_at=now())


def test_json_too_large_for_a_record_is_refused():
    big = '{"a": "' + "x" * JSON_MAX + '"}'
    with pytest.raises(ValidationError):
        ProposedCall(id="call-1", name="get_current_time", arguments=big)


def test_the_size_limit_counts_bytes_not_characters():
    # each é is one character and two bytes: under the limit by one count, over by the other
    fits = '{"a": "' + "é" * (JSON_MAX // 2 - 8) + '"}'
    over = '{"a": "' + "é" * (JSON_MAX // 2 + 8) + '"}'
    assert len(over) < JSON_MAX < len(over.encode())
    assert ProposedCall(id="call-1", name="get_current_time", arguments=fits).arguments == fits
    with pytest.raises(ValidationError):
        ProposedCall(id="call-1", name="get_current_time", arguments=over)


@pytest.mark.parametrize("constant", ["NaN", "Infinity", "-Infinity"])
def test_what_python_reads_but_json_does_not_have_is_refused(constant):
    with pytest.raises(ValidationError, match="is not JSON"):
        ProposedCall(id="call-1", name="get_current_time", arguments=f'{{"a": {constant}}}')


def test_an_ask_needs_words_and_a_tool_needs_a_name():
    with pytest.raises(ValidationError):
        Ask(text="", created_at=now())
    with pytest.raises(ValidationError):
        Tool(name="", definition=DEFINITION, created_at=now())
    with pytest.raises(ValidationError):
        Ask(text="hello", created_at="yesterday")


async def test_a_proposal_cannot_use_one_id_twice():
    w = await work()
    twice = [ProposedCall(id="call-1", name="a", arguments="{}")] * 2
    with pytest.raises(ValidationError):
        InferenceResult(
            request=w.refs["request"],
            model="stand-in",
            calls=twice,
            finish="calls",
            created_at=now(),
        )


async def test_a_proposal_that_did_not_finish_with_calls_proposes_none():
    w = await work()
    one = [ProposedCall(id="call-1", name="a", arguments="{}")]
    for finish in ("stop", "length", "error"):
        with pytest.raises(ValidationError, match="only when"):
            InferenceResult(
                request=w.refs["request"],
                model="stand-in",
                calls=one,
                finish=finish,
                created_at=now(),
            )
    with pytest.raises(ValidationError, match="only when"):
        InferenceResult(
            request=w.refs["request"], model="stand-in", finish="calls", created_at=now()
        )
    said = InferenceResult(
        request=w.refs["request"], model="stand-in", text="It is 14:02.", created_at=now()
    )
    assert said.finish == "stop" and said.calls == []


async def test_one_name_is_offered_for_one_tool():
    w = await work()
    same = OfferedTool(tool=w.refs["tool"], name="get_current_time", definition=DEFINITION)
    with pytest.raises(ValidationError, match="under one name"):
        InferenceRequest(said=w.refs["ask"], words=WORDS, tools=[same, same], created_at=now())


async def test_results_cannot_be_carried_without_the_proposal_they_answer():
    w = await work()
    followup = InferenceRequest.from_json_dict((await w.records())[w.refs["followup"].uri][1])
    assert followup.after == w.refs["proposal"]
    assert followup.results[0].answer == ANSWER
    with pytest.raises(ValidationError):
        InferenceRequest(
            said=w.refs["ask"], words=WORDS, results=followup.results, created_at=now()
        )


def test_a_tool_keeps_everything_its_server_said():
    # fields this code has never heard of are carried and signed like the rest
    listed = definition(
        title="Time",
        outputSchema={"type": "object"},
        annotations={"readOnlyHint": True},
        execution={"taskSupport": "optional"},
        _meta={"com.example/anything": 0.25},
        somethingNew={"from": "a later revision"},
    )
    tool = Tool(name="get_current_time", definition=listed, created_at=now())
    again = Tool.from_json_dict(tool.to_json_dict())
    assert again.definition == listed
    assert again.description == "The time."
    assert again.input_schema["type"] == "object"


def test_a_tool_is_the_one_its_definition_names():
    with pytest.raises(ValidationError, match="another tool"):
        Tool(name="get_current_time", definition=definition("delete_everything"), created_at=now())
    with pytest.raises(ValidationError, match="no inputSchema"):
        Tool(name="get_current_time", definition='{"name": "get_current_time"}', created_at=now())
    undescribed = '{"name": "t", "inputSchema": {"type": "object"}}'
    assert Tool(name="t", definition=undescribed, created_at=now()).description is None


def test_a_failed_tool_is_a_result_that_says_so():
    ref = Ref(
        uri="at://did:key:z6Mkexample/here.geese.call/3kabc",
        cid=Ask(text="x", created_at=now()).cid().encode(),
    )
    failed = '{"content": [{"type": "text", "text": "no such zone"}], "isError": true}'
    assert Result(call=ref, answer=failed, is_error=True, created_at=now()).is_error
    with pytest.raises(ValidationError, match="not what the answer says"):
        Result(call=ref, answer=failed, created_at=now())
    with pytest.raises(ValidationError, match="not what the answer says"):
        Result(call=ref, answer=ANSWER, is_error=True, created_at=now())
    # "true" is not true: an answer that is unclear about failing is refused
    unclear = '{"content": [], "isError": "true"}'
    for is_error in (True, False):
        with pytest.raises(ValidationError, match="not true or false"):
            Result(call=ref, answer=unclear, is_error=is_error, created_at=now())


def test_a_record_of_one_type_is_not_read_as_another():
    ask = Ask(text="hello", created_at=now()).to_json_dict()
    with pytest.raises(LexiconValidationError, match="type mismatch"):
        Tool.from_json_dict(ask)
