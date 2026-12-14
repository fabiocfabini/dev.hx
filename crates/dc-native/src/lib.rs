//! devcontainer.hx native module: the container engine (dc-core), exposed
//! to Scheme as `devcontainer-hx/native` via `#%require-dylib "libdc_native"`.
//! The terminal that runs the container's editor and shell is ddt's.

use steel::steel_vm::ffi::{FFIModule, RegisterFFIFn};

pub mod engine_ffi;

steel::declare_module!(create_module);

fn create_module() -> FFIModule {
    let mut module = FFIModule::new("devcontainer-hx/native");
    module
        .register_fn("dc-find-root", engine_ffi::find_root)
        .register_fn("dc-config-file", engine_ffi::config_file)
        .register_fn("dc-trusted?", engine_ffi::trusted)
        .register_fn("dc-trust!", engine_ffi::trust)
        .register_fn("dc-state", engine_ffi::container_state)
        .register_fn("dc-log-path", |root: String| engine_ffi::log_path(&root))
        .register_fn("dc-start", engine_ffi::start)
        .register_fn("dc-job-step", engine_ffi::Job::step)
        .register_fn("dc-job-done?", engine_ffi::Job::is_done)
        .register_fn("dc-job-error", engine_ffi::Job::error)
        .register_fn("dc-job-config-changed?", engine_ffi::Job::config_changed)
        .register_fn("dc-job-editor-argv", engine_ffi::Job::editor_argv)
        .register_fn("dc-job-shell-argv", engine_ffi::Job::shell_argv)
        .register_fn("dc-job-ssh-agent", engine_ffi::Job::ssh_agent)
        .register_fn("dc-set-ssh-agent!", engine_ffi::set_ssh_agent)
        .register_fn("dc-job-git", engine_ffi::Job::git)
        .register_fn("dc-set-git-credentials!", engine_ffi::set_git_credentials)
        .register_fn("dc-set-keymap-prefix!", engine_ffi::set_keymap_prefix)
        .register_fn(
            "dc-set-container-exclude!",
            engine_ffi::set_container_exclude,
        )
        .register_fn(
            "dc-set-container-grammars!",
            engine_ffi::set_container_grammars,
        );
    module
}
