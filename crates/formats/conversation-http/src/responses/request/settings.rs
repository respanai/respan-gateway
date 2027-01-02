//! The rest of a Responses request: tools and choice, text format, parts and
//! reasoning.

use super::{read::read_media, write::write_media};
use crate::Schema;
use crate::responses::OpenAiResponses;
use crate::schema::{
    Own, allowed_choice, decode_tools, each_tool, edit_native, effort_for, effort_name,
    location_value, no_such_tool, only, parse_effort, provided_fields, rest_of, search_of, set,
    take_location, take_strict, take_strings, untranslatable,
};
use respan_gateway_conversation::{
    Content, Effort, Input, ProviderTool, Reasoning, ResponseFormat, Tool, ToolChoice,
};
use respan_gateway_core::Fault;
use serde_json::{Map, Value, json};

// -------------------------------------------------------------------- tools

/// Request-native map of namespace name to description, stored once rather than
/// per function tool.
pub(in crate::responses) const NAMESPACE_DESCRIPTIONS: &str = "namespace_descriptions";

/// Function tools, the choice and whether calls may be parallel, as the
/// kind's.
pub(in crate::responses) fn read_tools(v: &Value, chat: &mut Input) {
    let (expanded, collision) = expanded_tools(&v["tools"]);
    // Keep the original list for Responses when joined names lose a tool.
    let tools = each_tool(&expanded, function_tool, provided)
        .map(|(tools, provided, all)| (tools, provided, all && !collision));
    let choice = match &v["tool_choice"] {
        Value::Null => Some(None),
        choice => read_choice(choice).map(Some),
    };
    let parallel = match &v["parallel_tool_calls"] {
        Value::Null => Some(None),
        parallel => parallel.as_bool().map(Some),
    };
    let keys = ["tools", "tool_choice", "parallel_tool_calls"];
    decode_tools::<OpenAiResponses>(chat, tools, choice, parallel, keys);
    let mut descriptions = Map::new();
    for tool in v["tools"].as_array().into_iter().flatten() {
        if tool["type"] == "namespace"
            && let (Some(name), Some(desc)) = (tool["name"].as_str(), tool["description"].as_str())
        {
            descriptions.insert(name.to_owned(), desc.into());
        }
    }
    if !descriptions.is_empty() {
        edit_native::<OpenAiResponses, _>(&mut chat.native, |f| {
            f.insert(NAMESPACE_DESCRIPTIONS.into(), descriptions.into());
        });
    }
}

/// Expand Responses namespaces into qualified function names for formats that
/// have no namespace container. Report whether two names joined alike.
fn expanded_tools(tools: &Value) -> (Value, bool) {
    let Some(tools) = tools.as_array() else {
        return (tools.clone(), false);
    };
    let mut collision = false;
    let mut expanded: Vec<Value> = Vec::new();
    for tool in tools {
        if tool["type"] != "namespace" {
            expanded.push(tool.clone());
            continue;
        }
        let Some(namespace) = tool["name"].as_str() else {
            continue;
        };
        for function in tool["tools"].as_array().into_iter().flatten() {
            if function["type"] != "function" {
                expanded.push(function.clone());
                continue;
            }
            let Some(name) = function["name"].as_str() else {
                continue;
            };
            let joined = format!("{namespace}__{name}");
            if tools
                .iter()
                .any(|other| other["type"] != "namespace" && other["name"] == joined)
            {
                collision = true;
                continue;
            }
            let mut function = function.clone();
            function["name"] = joined.as_str().into();
            function["namespace"] = namespace.into();
            if let Some(existing) = expanded.iter_mut().find(|other| other["name"] == joined) {
                collision = true;
                if existing["namespace"]
                    .as_str()
                    .is_some_and(|old| old.len() < namespace.len())
                {
                    *existing = function;
                }
            } else {
                expanded.push(function);
            }
        }
    }
    (expanded.into(), collision)
}

/// The original namespace and tool name for a qualified function offered by
/// this request. A top-level function with the same name takes precedence.
pub(in crate::responses) fn split<'a>(tools: &'a Value, name: &str) -> Option<(&'a str, &'a str)> {
    let tools = tools.as_array()?;
    if tools
        .iter()
        .any(|tool| tool["type"] != "namespace" && tool["name"] == name)
    {
        return None;
    }
    tools
        .iter()
        .filter(|group| group["type"] == "namespace")
        .filter_map(|group| {
            let namespace = group["name"].as_str()?;
            let own = group["tools"]
                .as_array()?
                .iter()
                .filter_map(|tool| {
                    let tool_name = tool["name"]
                        .as_str()
                        .filter(|_| tool["type"] == "function")?;
                    (format!("{namespace}__{tool_name}") == name).then_some(tool_name)
                })
                .next()?;
            Some((namespace, own))
        })
        .max_by_key(|(namespace, _)| namespace.len())
}

fn function_tool(tool: &Value) -> Option<Tool> {
    if tool["type"] != "function" {
        return None;
    }
    let description = match &tool["description"] {
        Value::Null => None,
        text => Some(text.as_str()?.to_owned()),
    };
    let mut kind = Tool::new(tool["name"].as_str()?, tool["parameters"].clone());
    kind.description = description;
    let fields = rest_of(tool, &["type", "name", "description", "parameters"]);
    kind.native = OpenAiResponses::native(fields);
    // Strict is on unless it is said; no other format has that default.
    kind.strict = None;
    take_strict::<OpenAiResponses>(&mut kind);
    Some(kind)
}

/// A web search tool, of any dated or preview `type`, or the code
/// interpreter.
fn provided(tool: &Value) -> Option<ProviderTool> {
    let kind = tool["type"].as_str()?;
    if kind == "code_interpreter" {
        let native = OpenAiResponses::native(rest_of(tool, &[]));
        return Some(ProviderTool::CodeExecution { native });
    }
    let search = kind == "web_search" || kind.starts_with("web_search_");
    if !search || kind == "web_search_call" {
        return None;
    }
    let mut fields = rest_of(tool, &[]);
    let mut allowed = Vec::new();
    if let Some(Value::Object(filters)) = fields.get_mut("filters") {
        allowed = take_strings(filters, "allowed_domains");
        if filters.is_empty() {
            fields.shift_remove("filters");
        }
    }
    let location = take_location(&mut fields, false);
    Some(search_of::<OpenAiResponses>(
        allowed,
        Vec::new(),
        location,
        fields,
    ))
}

/// The name of a function an `allowed_tools` choice lists.
fn allowed_function(t: &Value) -> Option<&str> {
    let named = t["type"] == "function" && only(t, &["type", "name"]);
    named.then(|| t["name"].as_str())?
}

fn read_choice(choice: &Value) -> Option<ToolChoice> {
    Some(match choice {
        Value::String(choice) => match choice.as_str() {
            "auto" => ToolChoice::Auto,
            "none" => ToolChoice::None,
            "required" => ToolChoice::Required,
            _ => return None,
        },
        choice if choice["type"] == "function" && only(choice, &["type", "name"]) => {
            ToolChoice::Tool(choice["name"].as_str()?.into())
        }
        choice if choice["type"] == "allowed_tools" => {
            let fields = rest_of(choice, &["type"]).into();
            allowed_choice(&fields, allowed_function)?
        }
        _ => return None,
    })
}

/// The kind's tools, choice and parallelism as the request's fields.
pub(in crate::responses) fn write_tools(
    chat: &Input,
    v: &mut Map<String, Value>,
) -> Result<(), Fault> {
    let tool = |t: &Tool| {
        let mut native = OpenAiResponses::fields(&t.native).clone();
        let name = native
            .get("namespace")
            .and_then(Value::as_str)
            .and_then(|namespace| t.name.strip_prefix(namespace)?.strip_prefix("__"))
            .unwrap_or(&t.name);
        let mut tool = Map::new();
        tool.insert("type".into(), "function".into());
        tool.insert("name".into(), name.into());
        if let Some(text) = &t.description {
            tool.insert("description".into(), text.as_str().into());
        }
        tool.insert("parameters".into(), t.parameters.clone());
        if let Some(strict) = t.strict {
            tool.insert("strict".into(), strict.into());
        }
        native.shift_remove("namespace");
        tool.extend(native);
        Value::Object(tool)
    };
    let descriptions = OpenAiResponses::fields(&chat.native)
        .get(NAMESPACE_DESCRIPTIONS)
        .and_then(Value::as_object);
    let mut tools = Vec::new();
    let mut namespaces: Vec<(String, Option<String>, Vec<Value>)> = Vec::new();
    for (t, value) in chat.tools.iter().zip(chat.tools.iter().map(tool)) {
        let native = OpenAiResponses::fields(&t.native);
        let Some(namespace) = native.get("namespace").and_then(Value::as_str) else {
            tools.push(value);
            continue;
        };
        if let Some((_, _, functions)) =
            namespaces.iter_mut().find(|(name, _, _)| name == namespace)
        {
            functions.push(value);
        } else {
            let description = descriptions
                .and_then(|d| d.get(namespace))
                .and_then(Value::as_str)
                .map(str::to_owned);
            namespaces.push((namespace.to_owned(), description, vec![value]));
        }
    }
    tools.extend(
        namespaces
            .into_iter()
            .map(|(name, description, functions)| {
                let mut namespace = Map::from_iter([
                    ("type".into(), "namespace".into()),
                    ("name".into(), name.into()),
                    ("tools".into(), functions.into()),
                ]);
                if let Some(description) = description {
                    namespace.insert("description".into(), description.into());
                }
                namespace.into()
            }),
    );
    for provided in &chat.provider_tools {
        let mut search = match provided {
            ProviderTool::WebSearch { .. } => json!({ "type": "web_search" }),
            // A container of OpenAI's choosing, unless the request names its own.
            ProviderTool::CodeExecution { .. } => {
                json!({ "type": "code_interpreter", "container": { "type": "auto" } })
            }
            _ => return Err(no_such_tool()),
        };
        let Some(search) = search.as_object_mut() else {
            continue;
        };
        // WARN: a search's blocked domains have no field here; dropped.
        if let ProviderTool::WebSearch {
            allowed_domains,
            user_location,
            ..
        } = provided
        {
            if !allowed_domains.is_empty() {
                search.insert(
                    "filters".into(),
                    json!({ "allowed_domains": allowed_domains }),
                );
            }
            let location = user_location.as_ref().map(|l| location_value(l, false));
            set(search, "user_location", location);
        }
        search.extend(provided_fields::<OpenAiResponses>(provided)?);
        tools.push(std::mem::take(search).into());
    }
    set(v, "tools", (!tools.is_empty()).then(|| tools.into()));
    let choice = match &chat.options.tool_choice {
        None => None,
        Some(ToolChoice::Auto) => Some("auto".into()),
        Some(ToolChoice::None) => Some("none".into()),
        Some(ToolChoice::Required) => Some("required".into()),
        Some(ToolChoice::Tool(name)) => Some(json!({ "type": "function", "name": name })),
        Some(ToolChoice::Allowed { names, required }) => {
            let tools: Vec<Value> = names
                .iter()
                .map(|n| json!({ "type": "function", "name": n }))
                .collect();
            let mode = if *required { "required" } else { "auto" };
            Some(json!({ "type": "allowed_tools", "mode": mode, "tools": tools }))
        }
        Some(_) => return Err(untranslatable("a tool choice this format has no form for")),
    };
    set(v, "tool_choice", choice);
    set(
        v,
        "parallel_tool_calls",
        chat.options.parallel_tool_calls.map(Into::into),
    );
    Ok(())
}

// -------------------------------------------------------------- text format

/// The structured output requirement of `text.format`, if the kind can say
/// all of it: then it leaves the request's `native`.
pub(in crate::responses) fn read_format(v: &Value, input: &mut Input) {
    let raw = &v["text"]["format"];
    let alone = raw.as_object().is_some_and(|m| m.len() == 1);
    let parsed = match raw["type"].as_str() {
        Some("text") if alone => Some(ResponseFormat::Text),
        Some("json_object") if alone => Some(ResponseFormat::JsonObject),
        Some("json_schema") => {
            let known = ["type", "name", "description", "schema", "strict"];
            let clean = raw
                .as_object()
                .is_some_and(|m| m.keys().all(|k| known.contains(&k.as_str())));
            let typed = raw["name"].is_string()
                && raw.get("description").is_none_or(Value::is_string)
                && raw.get("strict").is_none_or(Value::is_boolean)
                && raw["schema"].is_object();
            (clean && typed).then(|| ResponseFormat::JsonSchema {
                name: raw["name"].as_str().unwrap_or("response").into(),
                description: raw["description"].as_str().map(str::to_owned),
                schema: raw["schema"].clone(),
                strict: raw["strict"].as_bool(),
            })
        }
        _ => None,
    };
    let Some(parsed) = parsed else {
        return;
    };
    input.options.response_format = Some(parsed);
    edit_native::<OpenAiResponses, _>(&mut input.native, |native| {
        let Some(Value::Object(text)) = native.get_mut("text") else {
            return;
        };
        text.shift_remove("format");
        if text.is_empty() {
            native.shift_remove("text");
        }
    });
}

/// The request's `text`: its own fields, with the format the kind's
/// structured output requirement says.
pub(in crate::responses) fn write_format(input: &Input, out: &mut Map<String, Value>) {
    let own = OpenAiResponses::fields(&input.native).get("text").cloned();
    let mut text = own.unwrap_or_else(|| json!({}));
    let format = match &input.options.response_format {
        None => None,
        Some(ResponseFormat::Text) => Some(json!({ "type": "text" })),
        Some(ResponseFormat::JsonObject) => Some(json!({ "type": "json_object" })),
        Some(ResponseFormat::JsonSchema {
            name,
            description,
            schema,
            strict,
        }) => {
            let mut spec = json!({ "type": "json_schema", "name": name, "schema": schema });
            if let Some(description) = description {
                spec["description"] = description.as_str().into();
            }
            if let Some(strict) = strict {
                spec["strict"] = (*strict).into();
            }
            Some(spec)
        }
    };
    if let (Some(text), Some(format)) = (text.as_object_mut(), format) {
        text.insert("format".into(), format);
    }
    let empty = text.as_object().is_none_or(Map::is_empty);
    set(out, "text", (!empty).then_some(text));
}

/// A part the kind has a form for beyond text: an image or a file.
pub(in crate::responses) fn decode_part(p: &Value) -> Result<Option<Content>, Fault> {
    read_media(p)
}

/// A part of the kind's beyond text, as Responses writes it.
pub(in crate::responses) fn encode_part(c: &Content) -> Result<Value, Fault> {
    match c {
        Content::Image(m) | Content::Document(m) => Ok(write_media(c, m)),
        // WARN: audio, and reasoning outside an assistant, have no form here; dropped.
        _ => Ok(Value::Null),
    }
}

/// The kind's reasoning of `reasoning`: its effort, and a summary of `auto`
/// (the summaries `concise` and `detailed` have no form in the kind). What
/// else it holds stays in the request's `native`.
pub(in crate::responses) fn read_reasoning(input: &mut Input) {
    let mut r = Reasoning::default();
    edit_native::<OpenAiResponses, _>(&mut input.native, |native| {
        let Some(Value::Object(config)) = native.get_mut("reasoning") else {
            return;
        };
        let effort = config.get("effort").and_then(Value::as_str);
        let effort = match effort {
            Some("max") => Some(Effort::Max),
            effort => effort.and_then(parse_effort),
        };
        if let Some(effort) = effort {
            config.shift_remove("effort");
            r.effort = Some(effort);
        }
        if config.get("summary").and_then(Value::as_str) == Some("auto") {
            config.shift_remove("summary");
            r.summary = Some(true);
        }
        if config.is_empty() {
            native.shift_remove("reasoning");
        }
    });
    if r != Reasoning::default() {
        input.options.reasoning = Some(r);
    }
}

/// The request's `reasoning`: its own fields, with the kind's effort and
/// summary. Responses has no token budget: the effort nearest it is written.
pub(in crate::responses) fn write_reasoning(
    input: &Input,
    out: &mut Map<String, Value>,
) -> Result<(), Fault> {
    let mut config = OpenAiResponses::fields(&input.native)
        .get("reasoning")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let (Some(r), Some(config)) = (&input.options.reasoning, config.as_object_mut()) {
        if let Some(effort) = r.effort.or(r.budget_tokens.map(effort_for)) {
            config.insert("effort".into(), effort_name(effort)?.into());
        }
        match r.summary {
            Some(true) => _ = config.insert("summary".into(), "auto".into()),
            Some(false) => _ = config.shift_remove("summary"),
            None => {}
        }
    }
    let empty = config.as_object().is_none_or(Map::is_empty);
    set(out, "reasoning", (!empty).then_some(config));
    Ok(())
}
