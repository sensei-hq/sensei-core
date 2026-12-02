//! The memory-generalisation contract: the prompts the gateway is sent, the
//! request, and how its reply is read. Calling the gateway is
//! [`crate::api::handlers::knowledge`].

/// Stage-1 preamble for the generalise rewrite: turn a workspace-specific memory
/// into a portable rule. Mirrors `corrections_llm::SYSTEM` — a strict
/// JSON-only instruction the `reasoning` chain can honour deterministically.
/// Composed with [`GENERALISE_REPLY_CONTRACT`] via [`generalise_system_prompt`];
/// it deliberately stops before the reply format.
pub const GENERALISE_PREAMBLE: &str = "You rewrite a developer's workspace-specific memory into a portable, workspace-agnostic rule. \
Strip every workspace-specific identifier — workspace names, repository names, file paths, service names, person names, ticket ids — \
and restate the learning as a general principle that would apply across workspaces. \
Stay faithful: do not invent scope, do not add advice the original did not contain, do not reproduce the identifiers you removed.";

/// The reply contract shared by BOTH generalisation stages: the stage-1 rewrite
/// of a raw memory ([`GENERALISE_PREAMBLE`]) and the pre-publish polish of
/// already-dereferenced text (`model::collective::anonymize::GLOBAL_ANONYMISE_PREAMBLE`).
///
/// Shared rather than copy-pasted, and the two are NOT interchangeable elsewhere:
/// the stages differ in what they are GIVEN (a raw workspace memory vs. text whose
/// identifiers are already placeholders), which is why each keeps its own
/// preamble. But both replies are read by one function
/// ([`parse_generalise_response`]), so the JSON shape and the definition of a
/// safe example must be identical — stating them once is what makes that true.
/// A second copy could drift and silently teach one stage to leak.
pub const GENERALISE_REPLY_CONTRACT: &str = "Also invent ONE short illustrative example of the rule in action. \
The example must be SYNTHETIC: similar in SHAPE to the situation the rule came from, but made up — \
never a real name, path, identifier, ticket, or fragment of the input's code, and never a verbatim quote of the input. \
Use obviously generic stand-ins instead. If you cannot invent one faithfully, omit the field rather than copying from the input. \
Reply with ONLY a JSON object: {\"generalised\": <the rule as one or two plain sentences>, \"example\": <the synthetic example as one or two plain sentences, omitted if you have none>}. \
No prose, no code fences.";

/// Compose a stage preamble with the shared reply contract into the system
/// prompt actually sent.
pub fn generalise_system_prompt(stage_preamble: &str) -> String {
    format!("{stage_preamble} {GENERALISE_REPLY_CONTRACT}")
}

/// Build the whole stage-1 inference request. Extracted from the handler and
/// pure so a test can assert on the prompt that is genuinely SENT — asserting on
/// a prompt the test composed itself would pass even if the call site stopped
/// using the shared contract.
pub fn build_generalise_request(
    title: &str,
    content: &str,
) -> gateway::types::request::InferenceRequest {
    use gateway::types::capability::Capability;
    use gateway::types::request::{InferenceRequest, Message, MessageRole, Payload};
    InferenceRequest {
        capability: Capability::TextChat,
        model: None,
        router: None,
        // Faithful rewrite is synthesis — pin the seed `reasoning` chain
        // (embedded → ollama → cloud), same as the corrections summariser.
        chain: Some("reasoning".into()),
        payload: Payload::Chat {
            messages: vec![Message::text(
                MessageRole::User,
                build_generalise_message(title, content),
            )],
            system: Some(generalise_system_prompt(GENERALISE_PREAMBLE)),
            max_tokens: Some(GENERALISE_MAX_TOKENS),
            temperature: None,
            tools: Vec::new(),
        },
        budget: None,
        auth: None,
        panel: None,
        consensus: None,
        allow_fallback: true,
        credentials: std::collections::HashMap::new(),
        routing: None,
    }
}

/// The system prompt an [`gateway::types::request::InferenceRequest`] will send,
/// for tests that need to inspect it.
#[cfg(any(test, feature = "test-support"))]
pub fn system_prompt_of(req: &gateway::types::request::InferenceRequest) -> String {
    match &req.payload {
        gateway::types::request::Payload::Chat { system, .. } => {
            system.clone().expect("a system prompt is always sent")
        }
        _ => panic!("the generalise stages send a chat payload"),
    }
}

/// Token budget for the rewrite (one short JSON object; reasoning headroom).
pub const GENERALISE_MAX_TOKENS: u32 = 512;
/// Cap the memory body shown to the model so a runaway `content` can't blow the
/// request budget.
pub const GENERALISE_MAX_CONTENT: usize = 4000;

/// Build the user message: the memory's title + (bounded) content, asking the
/// model to restate it workspace-agnostic. Pure — mirrors
/// `corrections_llm::build_user_message`.
pub fn build_generalise_message(title: &str, content: &str) -> String {
    let body: String = content.chars().take(GENERALISE_MAX_CONTENT).collect();
    format!(
        "Memory title: {}\n\nMemory content:\n{}\n\nRewrite this as a workspace-agnostic rule.",
        title.replace('\n', " "),
        body,
    )
}

/// What a generalisation stage produces: the portable rule, plus an optional
/// SYNTHETIC illustration of it.
///
/// The example is deliberately `Option`: it is an illustration, not the payload.
/// A row generalised before examples existed, or a model that ignored the field,
/// yields `None` — never a minted stand-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generalisation {
    /// The workspace-agnostic rule. Always non-empty (a reply without it is not a
    /// generalisation at all).
    pub generalised: String,
    /// An invented example illustrating the rule — shaped like the original
    /// situation but containing none of it. `None` when the model gave none.
    pub example: Option<String>,
}

/// Parse the model's `{ "generalised": "...", "example": "..." }` object.
/// Tolerates surrounding prose / code fences by extracting the first `{ … }`.
/// Returns `None` when there is no usable RULE — the caller then degrades (503)
/// rather than fabricating a generalisation. Mirrors
/// `corrections_llm::parse_response`.
///
/// A missing, blank, or wrongly-typed `example` is NOT an error: the rule is the
/// payload and stands on its own, so an unusable illustration is dropped to
/// `None` rather than sinking a good rewrite — and nothing is substituted for it.
pub fn parse_generalise_response(content: &str) -> Option<Generalisation> {
    let start = content.find('{')?;
    let end = content.rfind('}')?;
    if end <= start {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&content[start..=end]).ok()?;
    let usable = |key: &str| -> Option<String> {
        v.get(key)
            .and_then(|t| t.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    Some(Generalisation { generalised: usable("generalised")?, example: usable("example") })
}
