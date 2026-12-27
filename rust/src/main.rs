mod cli;
mod secrets;
mod yaml_config;

use rustix::fs::{Access, access};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::future::Future;
use std::os::unix::{ffi::OsStrExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
        && access(path, Access::EXEC_OK).is_ok()
}

fn resolve(command: &OsStr) -> Result<PathBuf, u8> {
    if command.as_bytes().contains(&b'/') {
        let path = PathBuf::from(command);
        return match fs::metadata(&path) {
            Ok(_) if executable(&path) => Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(127),
            _ => Err(126),
        };
    }
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            let candidate = directory.join(command);
            if executable(&candidate) {
                // Match Go's exec.LookPath protection for relative PATH entries.
                return if candidate.is_absolute() {
                    Ok(candidate)
                } else {
                    Err(126)
                };
            }
        }
    }
    Err(127)
}

fn run_with_timeout<T>(
    timeout: Duration,
    operation: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "cannot initialize runtime")?;
    let result = runtime.block_on(async {
        tokio::time::timeout(timeout, operation)
            .await
            .map_err(|_| "secret loading timed out")?
    });
    // Exec or exit follows. A blocking resolver task must not delay either.
    runtime.shutdown_background();
    result
}

fn main() -> ExitCode {
    let cfg = match cli::parse(env::args_os().skip(1).collect()) {
        Ok(Some(cfg)) => cfg,
        Ok(None) => {
            eprintln!("{}", cli::USAGE);
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("secret-loader: {error}\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    // Resolve using the original PATH before issuing requests or injecting variables.
    let path = match resolve(&cfg.command[0]) {
        Ok(path) => path,
        Err(code) => {
            eprintln!("secret-loader: cannot resolve executable, check path and permissions");
            return ExitCode::from(code);
        }
    };
    let values = match run_with_timeout(cfg.timeout, secrets::load(&cfg)) {
        Ok(values) => values,
        Err(error) => {
            eprintln!("secret-loader: {error}");
            return ExitCode::FAILURE;
        }
    };
    let error = Command::new(path)
        .arg0(&cfg.command[0])
        .args(&cfg.command[1..])
        .envs(values)
        .exec();
    eprintln!("secret-loader: cannot execute application: {error}");
    ExitCode::from(126)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn returns_while_a_blocking_task_is_still_running() {
        for load_succeeded in [true, false] {
            let (unblock, blocked) = mpsc::channel();
            let (report, result) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                let outcome = run_with_timeout(Duration::from_millis(20), async {
                    let (start, started) = mpsc::sync_channel(0);
                    let task = tokio::task::spawn_blocking(move || {
                        start.send(()).unwrap();
                        let _ = blocked.recv();
                    });
                    started.recv_timeout(Duration::from_secs(2)).unwrap();
                    if load_succeeded {
                        return Ok(());
                    }
                    task.await.map_err(|error| error.to_string())
                });
                report.send(outcome).unwrap();
            });

            let outcome = result.recv_timeout(Duration::from_secs(5));
            let _ = unblock.send(());
            worker.join().unwrap();
            let expected = if load_succeeded {
                Ok(())
            } else {
                Err("secret loading timed out".to_owned())
            };
            assert_eq!(outcome.unwrap(), expected);
        }
    }
}
