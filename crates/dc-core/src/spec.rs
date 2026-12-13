//! The supported devcontainer.json subset, after variable substitution.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Keys we accept but don't act on (noted in the log).
pub const IGNORED: &[&str] = &[
    "forwardPorts",
    "appPort",
    "portsAttributes",
    "otherPortsAttributes",
    "hostRequirements",
    "customizations",
    "shutdownAction",
    "waitFor",
];

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Image(String),
    Build {
        dockerfile: PathBuf,
        context: PathBuf,
        args: BTreeMap<String, String>,
        target: Option<String>,
        options: Vec<String>,
    },
}

/// A lifecycle command: shell string, argv, or named parallel commands.
#[derive(Debug, Clone, PartialEq)]
pub enum Lifecycle {
    Shell(String),
    Argv(Vec<String>),
    Parallel(Vec<(String, Lifecycle)>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    pub name: Option<String>,
    pub config_file: PathBuf,
    pub root: PathBuf,
    pub source: Source,
    pub workspace_folder: String,
    /// `--mount` value for the workspace.
    pub workspace_mount: String,
    pub mounts: Vec<String>,
    pub run_args: Vec<String>,
    pub container_env: BTreeMap<String, String>,
    pub remote_env: BTreeMap<String, String>,
    pub container_user: Option<String>,
    pub remote_user: Option<String>,
    pub update_remote_user_uid: bool,
    pub override_command: bool,
    pub privileged: bool,
    pub init: bool,
    pub cap_add: Vec<String>,
    pub security_opt: Vec<String>,
    pub user_env_probe: String,
    pub initialize_command: Option<Lifecycle>,
    pub on_create_command: Option<Lifecycle>,
    pub update_content_command: Option<Lifecycle>,
    pub post_create_command: Option<Lifecycle>,
    pub post_start_command: Option<Lifecycle>,
    pub post_attach_command: Option<Lifecycle>,
    pub ignored: Vec<String>,
}

pub struct Vars<'a> {
    pub root: &'a Path,
    pub container_workspace: String,
    pub devcontainer_id: String,
    pub env: &'a dyn Fn(&str) -> Option<String>,
}

/// Replace `${...}` variables in one string. `${containerEnv:X}` is left as
/// is (resolved later, against the running container).
pub fn substitute(s: &str, v: &Vars) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let expr = &after[..end];
        let basename = |p: &str| p.rsplit('/').next().unwrap_or("").to_string();
        let local = v.root.to_string_lossy().to_string();
        let value = match expr {
            "localWorkspaceFolder" => Some(local.clone()),
            "localWorkspaceFolderBasename" => Some(basename(&local)),
            "containerWorkspaceFolder" => Some(v.container_workspace.clone()),
            "containerWorkspaceFolderBasename" => Some(basename(&v.container_workspace)),
            "devcontainerId" => Some(v.devcontainer_id.clone()),
            e if e.starts_with("localEnv:") || e.starts_with("env:") => {
                let spec = e.split_once(':').unwrap().1;
                let (name, default) = match spec.split_once(':') {
                    Some((n, d)) => (n, Some(d)),
                    None => (spec, None),
                };
                Some(
                    (v.env)(name)
                        .or(default.map(str::to_string))
                        .unwrap_or_default(),
                )
            }
            _ => None,
        };
        match value {
            Some(val) => out.push_str(&val),
            None => out.push_str(&rest[start..start + 2 + end + 1]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn subst_value(value: &Value, v: &Vars) -> Value {
    match value {
        Value::String(s) => Value::String(substitute(s, v)),
        Value::Array(a) => Value::Array(a.iter().map(|x| subst_value(x, v)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), subst_value(x, v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| match x {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn str_map(v: Option<&Value>) -> BTreeMap<String, String> {
    v.and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, x)| match x {
                    Value::String(s) => Some((k.clone(), s.clone())),
                    Value::Number(n) => Some((k.clone(), n.to_string())),
                    Value::Bool(b) => Some((k.clone(), b.to_string())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn lifecycle(v: Option<&Value>) -> Option<Lifecycle> {
    match v? {
        Value::String(s) if !s.trim().is_empty() => Some(Lifecycle::Shell(s.clone())),
        Value::Array(_) => {
            let argv = str_list(v);
            (!argv.is_empty()).then_some(Lifecycle::Argv(argv))
        }
        Value::Object(o) => {
            let parts: Vec<_> = o
                .iter()
                .filter_map(|(k, x)| lifecycle(Some(x)).map(|l| (k.clone(), l)))
                .collect();
            (!parts.is_empty()).then_some(Lifecycle::Parallel(parts))
        }
        _ => None,
    }
}

/// A `mounts` entry: string form as is, object form → `type=..,source=..,target=..`.
fn mount(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => {
            let mut parts = Vec::new();
            for key in ["type", "source", "target"] {
                if let Some(s) = o.get(key).and_then(Value::as_str) {
                    parts.push(format!("{key}={s}"));
                }
            }
            (!parts.is_empty()).then(|| parts.join(","))
        }
        _ => None,
    }
}

/// Read and interpret `config_file` for the workspace `root`.
pub fn load(
    root: &Path,
    config_file: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Spec, String> {
    // As the user knows it: relative to the project.
    let name = config_file
        .strip_prefix(root)
        .unwrap_or(config_file)
        .display();
    let text =
        std::fs::read_to_string(config_file).map_err(|e| format!("{name} can't be read: {e}"))?;
    let raw = crate::jsonc::parse(&text).map_err(|e| format!("{name} isn't valid JSON: {e}"))?;
    from_value(root, config_file, &raw, env)
}

pub fn from_value(
    root: &Path,
    config_file: &Path,
    raw: &Value,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Spec, String> {
    let obj = raw
        .as_object()
        .ok_or("devcontainer.json must be a JSON object")?;
    if obj.contains_key("dockerComposeFile") {
        return Err("Docker Compose dev containers (dockerComposeFile) are not supported".into());
    }
    if obj
        .get("features")
        .and_then(Value::as_object)
        .is_some_and(|f| !f.is_empty())
    {
        return Err(
            "Dev Container Features are not supported: install the tools in the Dockerfile instead"
                .into(),
        );
    }

    let basename = root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "workspace".into());
    let devcontainer_id = crate::util::workspace_id(root);
    // workspaceFolder may itself use variables; resolve it first.
    let pre = Vars {
        root,
        container_workspace: format!("/workspaces/{basename}"),
        devcontainer_id: devcontainer_id.clone(),
        env,
    };
    let workspace_folder = obj
        .get("workspaceFolder")
        .and_then(Value::as_str)
        .map(|s| substitute(s, &pre))
        .unwrap_or_else(|| format!("/workspaces/{basename}"));
    let vars = Vars {
        container_workspace: workspace_folder.clone(),
        ..pre
    };
    let v = subst_value(raw, &vars);
    let o = v.as_object().unwrap();

    let config_dir = config_file.parent().unwrap_or(root).to_path_buf();
    let source = if let Some(build) = o
        .get("build")
        .and_then(Value::as_object)
        .filter(|b| b.contains_key("dockerfile"))
    {
        let dockerfile = config_dir.join(
            build["dockerfile"]
                .as_str()
                .ok_or("build.dockerfile must be a string")?,
        );
        let context = config_dir.join(build.get("context").and_then(Value::as_str).unwrap_or("."));
        Source::Build {
            dockerfile,
            context,
            args: str_map(build.get("args")),
            target: build
                .get("target")
                .and_then(Value::as_str)
                .map(str::to_string),
            options: str_list(build.get("options")),
        }
    } else if let Some(df) = o.get("dockerFile").and_then(Value::as_str) {
        Source::Build {
            dockerfile: config_dir.join(df),
            context: config_dir.join(o.get("context").and_then(Value::as_str).unwrap_or(".")),
            args: BTreeMap::new(),
            target: None,
            options: Vec::new(),
        }
    } else if let Some(image) = o.get("image").and_then(Value::as_str) {
        Source::Image(image.to_string())
    } else {
        return Err("devcontainer.json needs \"image\" or \"build.dockerfile\"".into());
    };

    let workspace_mount = o
        .get("workspaceMount")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "type=bind,source={},target={workspace_folder}",
                root.display()
            )
        });
    let flag = |k: &str, default: bool| o.get(k).and_then(Value::as_bool).unwrap_or(default);

    Ok(Spec {
        name: o.get("name").and_then(Value::as_str).map(str::to_string),
        config_file: config_file.to_path_buf(),
        root: root.to_path_buf(),
        source,
        workspace_folder,
        workspace_mount,
        mounts: o
            .get("mounts")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(mount).collect())
            .unwrap_or_default(),
        run_args: str_list(o.get("runArgs")),
        container_env: str_map(o.get("containerEnv")),
        remote_env: str_map(o.get("remoteEnv")),
        container_user: o
            .get("containerUser")
            .and_then(Value::as_str)
            .map(str::to_string),
        remote_user: o
            .get("remoteUser")
            .and_then(Value::as_str)
            .map(str::to_string),
        update_remote_user_uid: flag("updateRemoteUserUID", true),
        override_command: flag("overrideCommand", true),
        privileged: flag("privileged", false),
        init: flag("init", false),
        cap_add: str_list(o.get("capAdd")),
        security_opt: str_list(o.get("securityOpt")),
        user_env_probe: o
            .get("userEnvProbe")
            .and_then(Value::as_str)
            .unwrap_or("loginInteractiveShell")
            .to_string(),
        initialize_command: lifecycle(o.get("initializeCommand")),
        on_create_command: lifecycle(o.get("onCreateCommand")),
        update_content_command: lifecycle(o.get("updateContentCommand")),
        post_create_command: lifecycle(o.get("postCreateCommand")),
        post_start_command: lifecycle(o.get("postStartCommand")),
        post_attach_command: lifecycle(o.get("postAttachCommand")),
        ignored: IGNORED
            .iter()
            .filter(|k| o.contains_key(**k))
            .map(|k| k.to_string())
            .collect(),
    })
}

/// Hash of everything that shapes the container: the config file and, for
/// builds, the Dockerfile. A change means the container should be rebuilt.
pub fn config_hash(spec: &Spec) -> String {
    let cfg = std::fs::read(&spec.config_file).unwrap_or_default();
    let df = match &spec.source {
        Source::Build { dockerfile, .. } => std::fs::read(dockerfile).unwrap_or_default(),
        Source::Image(_) => Vec::new(),
    };
    crate::util::hex16(crate::util::fnv(&[&cfg, &df]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env(name: &str) -> Option<String> {
        (name == "HOME").then(|| "/home/me".to_string())
    }

    fn spec(v: Value) -> Result<Spec, String> {
        from_value(
            Path::new("/home/me/proj"),
            Path::new("/home/me/proj/.devcontainer/devcontainer.json"),
            &v,
            &env,
        )
    }

    #[test]
    fn variables() {
        let s = spec(json!({
            "image": "img",
            "containerEnv": {
                "A": "${localWorkspaceFolder}",
                "B": "${localWorkspaceFolderBasename}-${containerWorkspaceFolder}",
                "C": "${localEnv:HOME}/x",
                "D": "${localEnv:NOPE:fallback}",
                "E": "${containerEnv:PATH}",
                "F": "${unknown}"
            }
        }))
        .unwrap();
        let e = &s.container_env;
        assert_eq!(e["A"], "/home/me/proj");
        assert_eq!(e["B"], "proj-/workspaces/proj");
        assert_eq!(e["C"], "/home/me/x");
        assert_eq!(e["D"], "fallback");
        assert_eq!(e["E"], "${containerEnv:PATH}");
        assert_eq!(e["F"], "${unknown}");
    }

    #[test]
    fn build_paths_are_relative_to_the_config_dir() {
        let s = spec(json!({
            "build": {"dockerfile": "Dockerfile", "context": "..", "args": {"V": "1"}, "target": "dev"}
        }))
        .unwrap();
        match s.source {
            Source::Build {
                dockerfile,
                context,
                args,
                target,
                ..
            } => {
                assert_eq!(
                    dockerfile,
                    Path::new("/home/me/proj/.devcontainer/Dockerfile")
                );
                assert_eq!(context, Path::new("/home/me/proj/.devcontainer/.."));
                assert_eq!(args["V"], "1");
                assert_eq!(target.as_deref(), Some("dev"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn workspace_defaults_and_overrides() {
        let s = spec(json!({"image": "i"})).unwrap();
        assert_eq!(s.workspace_folder, "/workspaces/proj");
        assert_eq!(
            s.workspace_mount,
            "type=bind,source=/home/me/proj,target=/workspaces/proj"
        );
        let s = spec(json!({
            "image": "i",
            "workspaceFolder": "/src/${localWorkspaceFolderBasename}",
            "workspaceMount": "source=${localWorkspaceFolder},target=${containerWorkspaceFolder},type=bind"
        }))
        .unwrap();
        assert_eq!(s.workspace_folder, "/src/proj");
        assert_eq!(
            s.workspace_mount,
            "source=/home/me/proj,target=/src/proj,type=bind"
        );
    }

    #[test]
    fn lifecycle_forms_and_mounts() {
        let s = spec(json!({
            "image": "i",
            "postCreateCommand": "pip install -r requirements.txt",
            "postStartCommand": ["echo", "hi"],
            "postAttachCommand": {"a": "echo a", "b": ["echo", "b"]},
            "onCreateCommand": "",
            "mounts": ["source=x,target=/x,type=volume", {"type": "bind", "source": "/s", "target": "/t"}],
            "forwardPorts": [3000]
        }))
        .unwrap();
        assert_eq!(
            s.post_create_command,
            Some(Lifecycle::Shell("pip install -r requirements.txt".into()))
        );
        assert_eq!(
            s.post_start_command,
            Some(Lifecycle::Argv(vec!["echo".into(), "hi".into()]))
        );
        assert!(matches!(s.post_attach_command, Some(Lifecycle::Parallel(ref p)) if p.len() == 2));
        assert_eq!(s.on_create_command, None);
        assert_eq!(
            s.mounts,
            vec![
                "source=x,target=/x,type=volume",
                "type=bind,source=/s,target=/t"
            ]
        );
        assert_eq!(s.ignored, vec!["forwardPorts"]);
        assert!(s.update_remote_user_uid && s.override_command);
    }

    #[test]
    fn refuses_features_compose_and_missing_source() {
        let e = spec(json!({"image": "i", "features": {"ghcr.io/x/y:1": {}}})).unwrap_err();
        assert!(e.contains("Features are not supported"), "{e}");
        assert!(spec(json!({"image": "i", "features": {}})).is_ok());
        let e = spec(json!({"dockerComposeFile": "dc.yml", "service": "app"})).unwrap_err();
        assert!(e.contains("Compose"), "{e}");
        assert!(spec(json!({"name": "x"})).unwrap_err().contains("image"));
    }
}
