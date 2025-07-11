#![allow(unused_crate_dependencies)]

use kitchen_sink::{KitchenSink, Origin};
use repo_url::Repo;
use std::io;
use std::io::{BufRead, Write};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let crates = KitchenSink::new_default().await?;
    assert!(std::env::args().count() < 2, "use stdin");

    for line in io::stdin().lock().lines() {
        let mut line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if !line.trim_start().starts_with("https://") {
            line = format!("https://github.com/{}", line.trim_start().trim_start_matches('/'));
        }
        if let Err(e) = check_repo(&line.trim(), &crates).await {
            eprintln!("{line}: {e}");
            let mut src = e.source();
            while let Some(e) = src {
                eprintln!(" {e}");
                src = e.source();
            }
        }
    }
    Ok(())
}

fn is_common(name: &str) -> bool {
    ["common", "cli", "dev", "server", "client", "core",
    "migration", "http", "directory", "service", "services", "utils", "tests"]
        .contains(&name)
}

async fn check_repo(line: &str, crates: &KitchenSink) -> Result<(), Box<dyn std::error::Error>> {
    let repo = Repo::new(line)?;
    if let Repo::GitHub(gh) | Repo::GitLab(gh) = repo.host() {
        print!("\nFetching {}/{}…", gh.owner, gh.repo);
        io::stdout().flush()?;
        let manifests = crates.inspect_repo_manifests(&repo).await?;
        println!(" {} found", manifests.len());
        for f in manifests {
            let manif = f.manifest;
            let path = f.inner_path;
            if let Some(pkg) = &manif.package {
                if path.contains("example") {
                    println!("// skip {path} {}", pkg.name());
                    continue;
                }
                if crates.crate_exists(&Origin::from_github(gh.clone(), pkg.name())) {
                    print!("// GIT alredy exists! ");
                } else if !is_common(pkg.name()) && crates.crate_exists(&Origin::from_crates_io_name(pkg.name())) {
                    print!("// {name} crate alredy exists! https://lib.rs/crates/{name} ", name = pkg.name());
                    if let Some(d) = pkg.description() {
                        print!("// {} // ", d.trim());
                    }
                } else if let Some(d) = pkg.description() {
                    println!("// {}: {}", pkg.name(), d.trim());
                }
                println!(
                    "github:{}/{}/{}\n,{}",
                    gh.owner,
                    gh.repo,
                    pkg.name,
                    if !path.is_empty() && path != pkg.name() { format!(" // in {path}") } else { String::new() }
                );
                println!();
            }
        }
    } else {
        eprintln!("Not supported host: {repo:?}");
    }
    Ok(())
}
