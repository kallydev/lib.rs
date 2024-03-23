use std::process::ExitStatus;
use std::path::Path;
use std::io;
use std::process::Command;
use std::process::Stdio;
use rand::distributions::Alphanumeric;
use cargo_toml::Lints;
use itertools::Itertools;
use ahash::{HashSet, HashSetExt};
use futures::future::try_join_all;
use log::{debug, error, info, warn};
use parking_lot::Mutex;
use rand::seq::SliceRandom;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use std::io::{BufRead, BufReader, Write};
use std::sync::Arc;

pub struct Docker {
    concurrency: u8,
    tag_name: &'static str,
    cwd: PathBuf,
    envs: Vec<String>,
}

impl Docker {
    pub fn new(tag_name: &'static str, cwd: PathBuf) -> Self {
        Self {
            concurrency: 4,
            tag_name,
            cwd,
            envs: Vec::new(),
        }
    }

    pub fn set_env(&mut self, var: &str, val: &str) {
        self.envs.push(format!("{var}={val}"));
    }

    pub fn build(&self, script: &str) -> io::Result<()> {
        let mut child = Command::new("docker")
            .current_dir(&self.cwd)
            .arg("build")
            .arg("-t").arg(self.tag_name)
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()?;

        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(script.as_bytes())?;
        drop(stdin);

        let res = child.wait()?;
        if !res.success() {
            return Err(io::Error::new(io::ErrorKind::Other, "Failed Docker build"));
        }
        Ok(())
    }

    pub fn set_concurrency(&mut self, concurrency: u8) {
        self.concurrency = concurrency;
    }

    pub fn run_script(&self, script: &str, dirs: &[(&str, &str, bool)], out_chan: Option<crossbeam_channel::Sender<Line>>) -> Result<(), anyhow::Error> {
        let mut cmd = Command::new("docker");
        cmd.current_dir(&self.cwd)
            .args(["run", "--rm", "-m3500m", "--oom-score-adj=-700", &format!("--cpus={}", self.concurrency)]);

        for &(from, to, ro_src) in dirs {
            let ro_src = if ro_src { ":ro" } else { "" };
            cmd.args(["-v", &format!("{from}:{to}{ro_src}")]);
        }
        for env in &self.envs {
            cmd.args(["-e", env]);
        }

        let mut child = cmd.args([self.tag_name, "bash", "-c", script])
            .stdin(Stdio::null())
            .stdout(if out_chan.is_some() { Stdio::piped() } else { Stdio::inherit() })
            .stderr(if out_chan.is_some() { Stdio::piped() } else { Stdio::inherit() })
            .spawn()?;

        if let Some(chan) = &out_chan {
            if let Some(io) = child.stdout.take() {
                streamfetch(BufReader::new(io), false, chan.clone());
            }
            if let Some(io) = child.stderr.take() {
                streamfetch(BufReader::new(io), true, chan.clone());
            }
        }

        let status = child.wait()?;
        if let Some(ch) = &out_chan {
            ch.send(Line::Eof(status));
        }

        if !status.success() {
            anyhow::bail!("exit failure {status:?}");
        }
        Ok(())
    }
}


pub(crate) enum Line {
    StdOut(String),
    StdErr(String),
    Eof(ExitStatus),
}

fn streamfetch(inp: impl BufRead + Send + 'static, is_stderr: bool, out_chan: crossbeam_channel::Sender<Line>) {
    std::thread::spawn(move || {
        for line in inp.lines().filter_map(|l| l.ok()) {
            if out_chan.send(if is_stderr { Line::StdErr(line) } else { Line::StdOut(line) }).is_err() {
                break;
            }
        }
    });
}
