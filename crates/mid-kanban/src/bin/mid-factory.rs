use anyhow::Result;
use clap::Parser;
use mid_kanban::cli::{MidFactoryCli, execute};

fn main() -> Result<()> {
    let cli = MidFactoryCli::parse();
    let output = execute(cli.args)?;
    if !output.is_empty() {
        println!("{output}");
    }
    Ok(())
}
