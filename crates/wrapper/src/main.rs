#[cfg(unix)]
mod cli;
#[cfg(unix)]
mod daemon_settings;
#[cfg(unix)]
mod daemon_sync;
#[cfg(unix)]
mod error;
#[cfg(unix)]
mod fs_util;
#[cfg(unix)]
mod generation;
#[cfg(unix)]
mod json;
#[cfg(unix)]
mod maintenance;
#[cfg(unix)]
mod proc_exec;
#[cfg(unix)]
mod progress;
#[cfg(unix)]
mod qualification;
#[cfg(unix)]
mod remote_download;
#[cfg(unix)]
mod runtime_env;
#[cfg(unix)]
mod shared_home;
#[cfg(unix)]
mod state;
#[cfg(unix)]
mod timezone;
#[cfg(unix)]
mod update;
#[cfg(unix)]
mod upstream_metadata;

#[cfg(unix)]
use {
    cli::{plan_public_dispatch, PublicDispatchRoute, UpstreamArgScan},
    error::LocalProductError,
    generation::{load_activated_generation, with_qualified_loaded_runtime, LocalWrapperRoots},
    runtime_env::{capture_termux_process_env, launch_upstream_runtime},
    std::ffi::OsString,
};

#[cfg(unix)]
fn launch(args: &[OsString], scan: &UpstreamArgScan) -> Result<(), LocalProductError> {
    let roots = LocalWrapperRoots::from_environment()?;
    if args.is_empty() {
        update::maybe_prompt_and_update_on_bare_launch(&roots);
    }
    let lease = || {
        maintenance::launch_lease(&roots.generation_root).map_err(|source| LocalProductError::Io {
            operation: "lease installed generation during launch",
            source,
        })
    };
    let mut guard = lease()?;
    let mut loaded = load_activated_generation(&roots)?.1;
    if guard.is_none() {
        // A first activation can race the absence check. Select again with
        // retention pinned, after the original activation lock is released.
        guard = Some(lease()?.ok_or(LocalProductError::NoCurrentGeneration)?);
        loaded = load_activated_generation(&roots)?.1;
    }
    let _lease = guard;
    with_qualified_loaded_runtime(&loaded, |assets| {
        Err(LocalProductError::Dispatch(launch_upstream_runtime(
            assets,
            &capture_termux_process_env(),
            &roots,
            args,
            scan,
        )))
    })
}

#[cfg(unix)]
fn run_public_main<I, S>(args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let original: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let scan = UpstreamArgScan::new(&original);
    let route = match plan_public_dispatch(original, &scan) {
        Ok(route) => route,
        Err(err) => {
            eprintln!("codex: {err}");
            return 2;
        }
    };
    match route {
        PublicDispatchRoute::Update(args) => {
            let action = match update::parse_update_args(&args) {
                Ok(action) => action,
                Err(err) => {
                    eprintln!("{err}");
                    return 2;
                }
            };
            update::run_update_action(action)
        }
        PublicDispatchRoute::Upstream(args) => match launch(&args, &scan) {
            Ok(()) => unreachable!("upstream launch replaces this process"),
            Err(err) => {
                eprintln!("codex: {err}");
                1
            }
        },
    }
}

#[cfg(unix)]
fn entry() -> ! {
    let mut args = std::env::args_os();
    let _ = args.next();
    std::process::exit(run_public_main(args));
}
#[cfg(unix)]
fn main() {
    entry();
}

#[cfg(not(unix))]
fn main() {
    eprintln!("codex: this build requires a Unix/Termux target");
    std::process::exit(1);
}

#[cfg(all(test, unix))]
pub(crate) mod tests;
