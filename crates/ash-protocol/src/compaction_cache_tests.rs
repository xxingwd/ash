//! Offline comparison of compaction projections under an ideal prefix cache.
use crate::{
    estimate::{estimate_request_shape, prompt_prefix},
    responses, test_support,
};
use ash_core::{Input, ModelContext, ModelItem, ModelRequest, ToolDefinition};
use serde_json::{json, Map, Value};
use std::sync::Arc;

type Body = Map<String, Value>;
const STEPS: usize = 5;
const COVERED_EXCHANGES: usize = 36;
const UNCACHED_PRICE: usize = 10;
const CACHED_PRICE: usize = 1;
const MIN_COST_SCORE: f64 = 95.0;

fn normalized_cost_score(cost: usize, baseline: usize) -> f64 {
    assert_ne!(baseline, 0, "cost score requires a nonzero baseline");
    let overrun = cost.saturating_sub(baseline) as f64 / baseline as f64;
    (100.0 - 100.0 * overrun).max(0.0)
}

// Prices are tenths of one uncached input token.
fn input_cost(input: usize, cached: usize) -> usize {
    (input - cached) * UNCACHED_PRICE + cached * CACHED_PRICE
}

fn minimum_hits(input: usize, baseline_cost: usize) -> usize {
    (input * UNCACHED_PRICE)
        .saturating_sub(baseline_cost)
        .div_ceil(UNCACHED_PRICE - CACHED_PRICE)
}

fn cost_units(cost: usize) -> f64 {
    cost as f64 / UNCACHED_PRICE as f64
}

fn tool_step(context: &mut ModelContext, step: usize, lines: usize) {
    let result = format!("step {step}: completed checks with detailed output\n").repeat(lines);
    context.push(
        Input::user(format!("Inspect component {step}")),
        vec![Arc::new(test_support::tool_result(
            &format!("call-{step}"),
            Ok(result.into()),
        ))],
    );
}

fn render(request: &ModelRequest, context: ModelContext) -> Body {
    responses::build_request(ash_core::ModelRequestRef {
        context: &context,
        ..request.view()
    })
}

struct Prefix {
    tokens: usize,
    first_change: String,
}

fn common_prefix(previous: &Body, next: &Body) -> Prefix {
    let tokens = prompt_prefix(previous, "fixture".into())
        .shared_tokens(&prompt_prefix(next, "fixture".into()));
    let first_change = ["model", "prompt_cache_key", "tools", "instructions"]
        .into_iter()
        .find(|key| previous.get(*key) != next.get(*key))
        .map_or_else(
            || {
                let previous = previous["input"].as_array().unwrap();
                let next = next["input"].as_array().unwrap();
                let matched = previous
                    .iter()
                    .zip(next)
                    .take_while(|(a, b)| a == b)
                    .count();
                if matched < previous.len().min(next.len()) {
                    format!("input[{matched}]")
                } else if previous.len() != next.len() {
                    format!("input[{matched}] (append/end)")
                } else {
                    "none".into()
                }
            },
            str::to_owned,
        );
    Prefix {
        tokens,
        first_change,
    }
}

struct Step {
    input: usize,
    payload: usize,
    tools: usize,
    prefix: Prefix,
    lost: usize,
}

impl Step {
    fn miss(&self) -> usize {
        self.input - self.prefix.tokens
    }

    fn cost(&self) -> usize {
        input_cost(self.input, self.prefix.tokens)
    }
}

fn simulate(request: &ModelRequest, warm: &Body, mut context: ModelContext) -> Vec<Step> {
    let mut last = warm.clone();
    (0..STEPS)
        .map(|step| {
            tool_step(&mut context, 48 + step, 100);
            let next = render(request, context.clone());
            let input = estimate_request_shape(&next);
            let prior = estimate_request_shape(&last);
            let mut prefix = common_prefix(&last, &next);
            prefix.tokens = prefix.tokens.min(prior).min(input);
            let step = Step {
                input,
                payload: serde_json::to_vec(&next).unwrap().len(),
                tools: next["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|item| item["type"] == "function_call_output")
                    .count(),
                lost: prior - prefix.tokens,
                prefix,
            };
            last = next;
            step
        })
        .collect()
}

fn summary_input_tokens(request: &ModelRequest, context: &ModelContext) -> usize {
    let mut prefix = ModelContext::default();
    for (input, items) in &context.history()[..COVERED_EXCHANGES] {
        prefix.push(input.as_ref().clone(), items.clone());
    }
    // Approximate the first production summary attempt for this text-only fixture:
    // 8 Ki tokens split across the tool bodies, plus request framing and metadata.
    let per_tool_bytes = 8192 * 4 / COVERED_EXCHANGES;
    assert_eq!(
        prefix.replace_history_items(|item| {
            let mut call = item.tool_call()?.clone();
            let text = &mut call.result.as_mut().ok()?.text;
            let head = text.floor_char_boundary(per_tool_bytes / 2);
            let tail = text.ceil_char_boundary(text.len() - (per_tool_bytes - head));
            text.replace_range(head..tail, "\n[tool body omitted for summary]\n");
            Some(ModelItem::ToolCall(call))
        }),
        COVERED_EXCHANGES,
    );
    let summary = ModelRequest {
        model: request.model.clone(),
        session_id: request.session_id,
        system: Some("Create a concise handoff of the supplied conversation prefix. Preserve constraints, decisions, verification and next steps.".into()),
        context: ModelContext::default().with_current(
            Input::user(prefix.compact_prompt().unwrap().unwrap()),
            vec![],
        ),
        tools: vec![],
        max_tokens: Some(4096),
    };
    estimate_request_shape(&responses::build_request(summary.view()))
}

struct Outcome {
    first_score: f64,
    final_score: f64,
    break_even: Option<usize>,
}

fn report(name: &str, steps: &[Step], baseline: &[Step], summary_tokens: usize) -> Outcome {
    let first = &steps[0];
    let raw_first = &baseline[0];
    let saved_pct = |after, before| 100.0 * (1.0 - after as f64 / before as f64);
    println!(
        "{name}: first input={} (-{:.1}%), payload={} B (-{:.1}%), tool results={}, first change={}",
        first.input,
        saved_pct(first.input, raw_first.input),
        first.payload,
        saved_pct(first.payload, raw_first.payload),
        first.tools,
        first.prefix.first_change,
    );
    let min_hits = minimum_hits(first.input, raw_first.cost());
    println!(
        "  first-step break-even (before summary overhead): prefix >= {min_hits} tokens ({:.2}% of input); actual prefix={}",
        100.0 * min_hits as f64 / first.input as f64,
        first.prefix.tokens,
    );
    let mut total_cost = input_cost(summary_tokens, 0);
    let first_score = normalized_cost_score(total_cost + first.cost(), raw_first.cost());
    println!("  one-time summary input={summary_tokens} (cold)");
    let mut baseline_cost = 0;
    let mut break_even = None;
    for (i, (step, raw)) in steps.iter().zip(baseline).enumerate() {
        total_cost += step.cost();
        baseline_cost += raw.cost();
        if total_cost <= baseline_cost && break_even.is_none() {
            break_even = Some(i + 1);
        }
        println!(
            "  step {}: input={}, prefix={}, hit={:.2}%, miss={}, prior prefix lost={}, cost={:.1}, cumulative={:.1} ({:+.1} vs unchanged), cumulative score={:.2}",
            i + 1,
            step.input,
            step.prefix.tokens,
            100.0 * step.prefix.tokens as f64 / step.input as f64,
            step.miss(),
            step.lost,
            cost_units(step.cost()),
            cost_units(total_cost),
            cost_units(total_cost) - cost_units(baseline_cost),
            normalized_cost_score(total_cost, baseline_cost),
        );
    }
    let total = steps.iter().map(|s| s.input).sum::<usize>();
    let misses = steps.iter().map(Step::miss).sum::<usize>();
    let final_score = normalized_cost_score(total_cost, baseline_cost);
    println!(
        "  {STEPS} normal steps: input={total}, weighted hit={:.2}%, total miss={misses}; total cost incl. summary={:.1}, savings={:.1}%, score={final_score:.2}, break-even={}",
        saved_pct(misses, total),
        cost_units(total_cost),
        saved_pct(total_cost, baseline_cost),
        break_even.map_or_else(|| format!("not within {STEPS} steps"), |step| step.to_string()),
    );
    Outcome {
        first_score,
        final_score,
        break_even,
    }
}

#[test]
fn compaction_prefix_cache_comparison() {
    let mut request = test_support::request(vec![]);
    request.system = Some("Inspect inputs and preserve evidence and constraints.\n".repeat(96));
    request.tools.push(ToolDefinition {
        name: "tool".into(),
        description: "Return inspection logs".into(),
        output_schema: None,
        parameters_schema: json!({"type": "object", "properties": {}}),
    });
    let mut original = ModelContext::default();
    for step in 0..48 {
        tool_step(&mut original, step, 350);
    }
    let warm = render(&request, original.clone());
    let baseline = simulate(&request, &warm, original.clone());

    let mut tail = original.clone();
    let replaced = tail.replace_history_items(|item| {
        let mut call = item.tool_call()?.clone();
        if call.id.as_str() != "call-47" {
            return None;
        }
        let text = &mut call.result.as_mut().ok()?.text;
        let tail = text.len() - 1024;
        let omitted = format!(
            "\n[{} bytes omitted from historical tool result; not a readable reference]\n",
            tail - 4096,
        );
        text.replace_range(4096..tail, &omitted);
        Some(ModelItem::ToolCall(call))
    });
    assert_eq!(replaced, 1);
    let tail = simulate(&request, &warm, tail);

    let summary_tokens = summary_input_tokens(&request, &original);
    original.compact(COVERED_EXCHANGES, "Handoff: checks for components 0–35 completed.\nHistorical user quote: Inspect component 0.\nFinal answer: validation passed; continue with the remaining components.".into()).unwrap();
    let compacted = simulate(&request, &warm, original);

    println!(
        "Input cost units: cache miss = 1, prefix hit = 0.1; no output or cache-write surcharge."
    );
    let unchanged = report("unchanged", &baseline, &baseline, 0);
    let light = report("late tool clip", &tail, &baseline, 0);
    let deep = report(
        "summary + retained suffix",
        &compacted,
        &baseline,
        summary_tokens,
    );
    assert_eq!(unchanged.break_even, Some(1));
    assert!(light.break_even.is_some_and(|step| step <= STEPS));
    assert!(deep.break_even.is_some_and(|step| step <= 4));
    assert!(
        light.first_score >= MIN_COST_SCORE && light.final_score >= MIN_COST_SCORE,
        "light clipping must score at least {MIN_COST_SCORE} at step 1 and {STEPS}: {:.2}, {:.2}",
        light.first_score,
        light.final_score,
    );
    assert!(
        deep.final_score >= MIN_COST_SCORE,
        "deep compaction must score at least {MIN_COST_SCORE} by step {STEPS}: {:.2}",
        deep.final_score,
    );
    assert!(compacted[0].input < baseline[0].input / 2);
    assert!(compacted[0].tools < baseline[0].tools);
    assert_eq!(baseline[0].lost, 0);
    assert!(tail[0].lost > 0 && tail[0].prefix.tokens > baseline[0].prefix.tokens * 9 / 10);
    assert_eq!(compacted[0].prefix.first_change, "input[0]");
    assert!(compacted[0].prefix.tokens < tail[0].prefix.tokens);
    assert!(compacted[1..].iter().all(|step| step.lost == 0));
    assert!(tail[0].miss() > baseline[0].miss());
    assert!(tail[1].cost() < baseline[1].cost());
    assert!(compacted[0].cost() > baseline[0].cost());
}

#[test]
fn normalized_cost_score_accepts_at_most_five_percent_over_baseline() {
    assert_eq!(normalized_cost_score(800, 1000), 100.0);
    assert_eq!(normalized_cost_score(1050, 1000), MIN_COST_SCORE);
    assert!(normalized_cost_score(1051, 1000) < MIN_COST_SCORE);
    assert_eq!(normalized_cost_score(2000, 1000), 0.0);
}

#[test]
fn input_cost_charges_cached_tokens_one_tenth_and_rounds_required_prefix_up() {
    assert_eq!(input_cost(100, 90), 190);
    assert_eq!(minimum_hits(95, 190), 85);
    assert!(input_cost(95, 84) > 190);
    assert!(input_cost(95, 85) <= 190);
}
