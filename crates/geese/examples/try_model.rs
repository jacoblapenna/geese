//! Ask a model one thing by hand, the way a model peer would, and print
//! what it proposes. It is how to find out whether a model endpoint is
//! reachable and whether the model behind it proposes tool calls, before
//! a peer is put in front of it.
//!
//! ```bash
//! cargo run -p geese --example try_model -- \
//!     https://example.com/v1 your-model "Use the echo tool to say honk."
//! ```
//!
//! The model is offered one tool, `echo`, and nothing is run: a proposal
//! is only a proposal. Give a fourth argument and it is shown as the
//! tool's answer, to see what the model says once a result is back.

use std::time::Duration;

use fastatp::crypto::{SIGNING_ALGORITHM, Signer};
use geese::inference::{Conversation, Model, OpenAi, Rote, Turn};
use geese::records::{OfferedTool, Ref, Tool};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let given: Vec<String> = std::env::args().skip(1).collect();
    let [endpoint, model, words, answer @ ..] = given.as_slice() else {
        return Err("usage: try_model ENDPOINT MODEL WORDS [ANSWER]".into());
    };
    let echo = json!({
        "name": "echo",
        "description": "Say back the text given.",
        "inputSchema": {
            "type": "object",
            "properties": { "text": { "type": "string", "description": "What to say back." } },
            "required": ["text"],
        },
    });
    let record = fastatp::json::to_value(&echo)?;
    // no service peer is behind this tool, so its record is in nobody's
    // repo: a key made now and thrown away
    let nobody = Signer::generate(SIGNING_ALGORITHM).did_key();
    let offered = OfferedTool {
        tool: Ref::to(
            &nobody,
            <Tool as fastatp::lexicon::Lexicon>::NSID,
            "echo",
            &record,
        )?,
        name: "echo".to_owned(),
        definition: echo.to_string(),
    };
    // `rote` as the endpoint asks the stand-in model, which needs none
    let mut model: Box<dyn Model> = match endpoint.as_str() {
        "rote" => Box::new(Rote),
        endpoint => Box::new(OpenAi::new(endpoint, model, Duration::from_secs(600))?),
    };
    let mut conversation = Conversation {
        tools: vec![offered],
        turns: vec![Turn::User(words.clone())],
    };
    let started = std::time::Instant::now();
    let proposal = model.propose(&conversation).await?;
    println!("{} took {:.1?}", model.name(), started.elapsed());
    println!("{proposal:#?}");
    if let (Some(answer), Some(call)) = (answer.first(), proposal.calls.first()) {
        let id = call.id.clone();
        conversation.turns.push(Turn::Proposed {
            text: proposal.text,
            calls: proposal.calls,
        });
        conversation.turns.push(Turn::Answered {
            id,
            answer: json!({ "content": [{ "type": "text", "text": answer }] }).to_string(),
            is_error: false,
        });
        let started = std::time::Instant::now();
        let last = model.propose(&conversation).await?;
        println!("then, in {:.1?}:\n{last:#?}", started.elapsed());
    }
    Ok(())
}
