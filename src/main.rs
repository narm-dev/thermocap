use std::env;
use std::process;
use thermocap::cli::{is_smc_helper_invocation, run_cli, run_smc_helper_mode};

fn main() {
    // Restore standard Unix SIGPIPE behavior so piping to `head`, `jq`, etc. exits cleanly.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    let mut args = env::args();
    let argv0 = args.next();
    let rest: Vec<String> = args.collect();

    let code = if is_smc_helper_invocation(argv0.as_deref()) {
        run_smc_helper_mode(&rest)
    } else {
        run_cli(&rest)
    };

    process::exit(code);
}
