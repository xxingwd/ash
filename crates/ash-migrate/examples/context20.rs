//! Offline schema 19 context conversion. No legacy decoding enters the runtime.
use ash_core::{ContextRecord, ContextUpdate};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Write};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum LegacyPart {
    Context { update: ContextUpdate },
    ContextBaseline { values: Vec<ContextUpdate> },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ContextPart20 {
    Context {
        update: ContextRecord,
    },
    ContextBaseline {
        values: Vec<ContextRecord>,
        system: String,
    },
}

fn convert(part: LegacyPart) -> ContextPart20 {
    match part {
        LegacyPart::Context { update } => ContextPart20::Context {
            update: ContextRecord::new(update),
        },
        LegacyPart::ContextBaseline { values } => {
            let mut values: Vec<_> = values.into_iter().map(ContextRecord::new).collect();
            values.push(ContextRecord::new(ContextUpdate::Section {
                source: "migration".into(),
                key: "schema19".into(),
                text: Some("This window was converted from schema 19. The original system prompt, environment and internal response boundaries were not recorded and are unknown. The context bodies below were reconstructed from stored typed observations during migration; they are not evidence of the original system bytes. Subsequent host observations establish current context. Old provider continuations are invalidated at execution boundaries.".into()),
            }));
            let system = ash_core::render_system(&values);
            ContextPart20::ContextBaseline { values, system }
        }
    }
}

pub fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut output = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let converted = convert(serde_json::from_str(&line?)?);
        serde_json::to_writer(&mut output, &converted)?;
        writeln!(output)?;
    }
    Ok(())
}
