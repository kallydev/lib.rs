use tokio::task::JoinSet;
use anyhow::bail;
use kitchen_sink::{stopped, KitchenSink};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex}, process::ExitCode,
};

#[tokio::main]
async fn main() -> ExitCode {
    let crates = Arc::new(KitchenSink::new_default().await.unwrap());

    if let Err(e) = run(crates).await {
        eprintln!("••• error: {e}");
        for c in e.chain() {
            eprintln!("•   error: -- {c}");
        }
        ExitCode::FAILURE
    } else {
        eprintln!("finished");
        ExitCode::SUCCESS
    }
}

async fn run(crates: Arc<KitchenSink>) -> Result<(), anyhow::Error> {
    let all_crates = crates.index().unwrap().all_crates();
    let mut waiting = JoinSet::new();
    let concurrency = Arc::new(tokio::sync::Semaphore::new(16));
    let seen = Arc::new(Mutex::new(HashSet::new()));
    for o in all_crates {
        if stopped() {
            eprintln!("STOPPING");
            break;
        }
        let crates = Arc::clone(&crates);
        let concurrency = Arc::clone(&concurrency);
        let seen = Arc::clone(&seen);
        waiting.spawn(async move {
            if stopped() { bail!("stop"); }
            let _f = concurrency.acquire().await?;
            print!("{}… ", o.short_crate_name());
            let c = match crates.rich_crate_version_async(&o).await {
                Ok(c) => c,
                Err(e) => {
                    println!("{e}");
                    return Ok(()); // don't stop entire process due to one failed crate
                }
            };
            for a in c.authors().iter().filter(|a| a.email.is_some()) {
                if let Some(email) = a.email.as_ref() {
                    {
                        let mut seen = seen.lock().unwrap();
                        if seen.contains(email) {
                            continue;
                        }
                        seen.insert(email.clone());
                    }
                    if stopped() { bail!("stop"); }

                    if let Err(err) = crates.index_email(email, a.name.as_deref()).await {
                        eprintln!("•• {email}: {err}");
                    }
                }
            }
            Ok::<_, anyhow::Error>(())
        });
    }
    if stopped() {
        eprintln!("waiting for shutdown");
        waiting.shutdown().await;
        return Ok(());
    }
    while let Some(res) = waiting.join_next().await {
        res??;
    }
    Ok(())
}
