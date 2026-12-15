use clap::Parser;
use vmware_exporter::{cli::Args, runtime};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    runtime::run(Args::parse()).await
}
