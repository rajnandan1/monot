//! The environment of a program that a test starts.

use std::process::Command;

pub trait CleanEnv {
    /// `env_clear` that keeps where a coverage run (`cargo llvm-cov`) wants the program's counts. Without that
    /// variable, code that only a started program runs counts as not covered.
    fn clean_env(&mut self) -> &mut Command;
}

impl CleanEnv for Command {
    fn clean_env(&mut self) -> &mut Command {
        self.env_clear().envs(std::env::var_os("LLVM_PROFILE_FILE").map(|path| ("LLVM_PROFILE_FILE", path)))
    }
}
