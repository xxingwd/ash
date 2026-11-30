//! Keep the released schema 20 script's example target; the codec is offline.
#[path = "../../ash-migrate/examples/context20.rs"]
mod context20;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    context20::main()
}
