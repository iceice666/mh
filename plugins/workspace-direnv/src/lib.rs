//! Run the agent's shell in the direnv environment of its working directory.

use std::ffi::OsStr;

use contract_tools::{ShellLaunch, ShellWrapper};
use mh_core::{Context, Intercept, Manifest, Plugin, async_trait};
use rustix::fs::{Access, access};

pub struct WorkspaceDirenv;

#[async_trait]
impl Plugin for WorkspaceDirenv {
    fn manifest(&self) -> Manifest {
        Manifest::new("workspace-direnv")
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        ctx.on::<ShellLaunch>(|mut launch: ShellLaunch| async move {
            // Let direnv find and check the .envrc itself. Never source it or
            // allow it on behalf of the user.
            if launch.wrapper.is_none() {
                launch.wrapper = std::env::var_os("PATH").as_deref().and_then(wrapper);
            }
            Ok(Intercept::Continue(launch))
        })?;
        Ok(())
    }
}

fn wrapper(path: &OsStr) -> Option<ShellWrapper> {
    // Do not let a relative PATH entry pick a launcher from the session's workspace.
    let program = std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("direnv"))
        .find(|path| path.is_file() && access(path, Access::EXEC_OK).is_ok())?;
    Some(ShellWrapper {
        program,
        args: vec!["exec".into(), ".".into()],
    })
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn no_launcher_when_direnv_is_missing_from_absolute_path_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = std::env::join_paths([std::path::Path::new("."), dir.path()]).unwrap();
        assert!(wrapper(&path).is_none());
    }

    #[test]
    fn loads_only_approved_environment_for_the_working_directory() {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let Some(wrapper) = wrapper(&path) else {
            eprintln!("skipping direnv integration test: direnv is not installed");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let nested = project.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let command = || {
            let mut command = Command::new(&wrapper.program);
            command
                .env_clear()
                .env("HOME", dir.path())
                .env("PATH", &path)
                .env("XDG_CONFIG_HOME", dir.path().join("config"))
                .env("XDG_DATA_HOME", dir.path().join("data"));
            command
        };
        let envrc = project.join(".envrc");
        std::fs::write(&envrc, "export MH_DIRENV_TEST=project\n").unwrap();
        let run = |cwd: &std::path::Path| {
            command()
                .current_dir(cwd)
                .args(&wrapper.args)
                .args(["/bin/sh", "-c", "printf '%s' \"${MH_DIRENV_TEST:-plain}\""])
                .output()
                .unwrap()
        };
        let blocked = run(&nested);
        assert!(!blocked.status.success());
        assert!(blocked.stdout.is_empty());
        assert!(String::from_utf8_lossy(&blocked.stderr).contains("direnv allow"));

        let allow = command()
            .current_dir(&project)
            .arg("allow")
            .output()
            .unwrap();
        assert!(allow.status.success(), "{allow:?}");
        let loaded = run(&nested);
        assert!(loaded.status.success(), "{loaded:?}");
        assert_eq!(loaded.stdout, b"project");
        let plain = run(dir.path());
        assert!(plain.status.success(), "{plain:?}");
        assert_eq!(plain.stdout, b"plain");

        std::fs::write(&envrc, "export MH_DIRENV_TEST=changed\n").unwrap();
        let blocked = run(&nested);
        assert!(!blocked.status.success());
        assert!(blocked.stdout.is_empty());
    }
}
