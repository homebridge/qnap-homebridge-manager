//! The images this package leaves behind on system-docker, where no UI can clean them up.
//!
//! Every task that removes a container or downloads an image ends by removing the images nothing needs any more: the
//! image of a backup that was replaced or deleted, the image of a removed instance, the image a failed create
//! downloaded, the old image after a switch to another one. An image (or one name of it) goes only when no container
//! of system-docker uses it, in any state, and it is this package's:
//!
//! - an untagged image whose `RepoDigests` repositories all look like Homebridge (the rule of
//!   `discover::homebridge_repository`), or that a container this task removed used;
//! - a name (`repo:tag`) that looks like Homebridge, or that a container this task removed was created from (or this
//!   task downloaded), as long as no instance names it as its image and no other running task is about to use it.
//!
//! A name that another task has just downloaded is protected by that task's instance (or by the task itself), so it
//! is never taken away before its container exists. Other packages keep their own images on system-docker: their names
//! and untagged images whose digests are not all Homebridge's stay, and nothing is forced or pruned.

use crate::{discover, spec};
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};

/// An image a task let go of: the container that used it is gone, or the task downloaded it for nothing.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Released {
    /// The image id (empty when not known).
    pub id: String,
    /// The name it was created from or downloaded as (empty when not known).
    pub reference: String,
}

/// What may go: `target` is what `DELETE /images/<target>` gets (an id, a `repo:tag` or a `repo@digest`), `label` a
/// short name for the log.
#[derive(Debug, Clone, PartialEq)]
pub struct Leftover {
    pub target: String,
    pub label: String,
}

/// An image name as Docker writes it in `RepoTags`: Docker Hub's implicit prefixes removed, `:latest` added.
pub fn canonical(reference: &str) -> String {
    let (_, tag) = spec::split_image(reference);
    format!("{}:{tag}", spec::canonical_repo(reference))
}

fn tags(image: &Value) -> Vec<&str> {
    image["RepoTags"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|t| *t != "<none>:<none>").collect()
}

/// The `repo@digest` references of an image.
fn digests(image: &Value) -> Vec<&str> {
    image["RepoDigests"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|rd| rd.contains('@')).collect()
}

/// The repositories in an image's `RepoDigests`.
fn digest_repos(image: &Value) -> BTreeSet<String> {
    digests(image)
        .into_iter()
        .filter_map(|rd| rd.split_once('@').map(|(repo, _)| repo.to_string()))
        .filter(|repo| !repo.is_empty() && repo != "<none>")
        .collect()
}

fn short(id: &str) -> String {
    id.trim_start_matches("sha256:").chars().take(12).collect()
}

/// The images of `images` (`GET /images/json`) that may go, as names and ids to delete. `used` holds the image ids of
/// system-docker's containers, `protected` the canonical names that instances or other running tasks need, and
/// `released` what this task let go of.
pub fn leftovers(images: &[Value], used: &HashSet<String>, protected: &HashSet<String>, released: &[Released]) -> Vec<Leftover> {
    let mut out = Vec::new();
    for image in images {
        let Some(id) = image["Id"].as_str().filter(|id| !id.is_empty()) else { continue };
        if used.contains(id) {
            continue;
        }
        let released_here = |r: &Released| r.id.is_empty() || r.id == id;
        let names = tags(image);
        if !names.is_empty() {
            for name in names {
                let c = canonical(name);
                if protected.contains(&c) {
                    continue;
                }
                let ours = discover::homebridge_repository(&spec::canonical_repo(name))
                    || released.iter().any(|r| !r.reference.is_empty() && canonical(&r.reference) == c && released_here(r));
                if ours {
                    out.push(Leftover { target: name.to_string(), label: name.to_string() });
                }
            }
            continue;
        }
        let repos = digest_repos(image);
        let homebridge = !repos.is_empty() && repos.iter().all(|r| discover::homebridge_repository(r));
        if !(homebridge || released.iter().any(|r| r.id == id)) {
            continue;
        }
        let label = match repos.iter().next() {
            Some(r) => format!("{r} ({})", short(id)),
            None => short(id),
        };
        if repos.len() > 1 {
            // Docker refuses to delete an image by id when its references span several repositories (409, "must be
            // forced"): each reference goes on its own, and the last one takes the image with it.
            out.extend(digests(image).into_iter().map(|rd| Leftover { target: rd.to_string(), label: label.clone() }));
        } else {
            out.push(Leftover { target: id.to_string(), label });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What system-docker can hold besides Homebridge's images: another package's (tagged, built locally, their base
    /// images).
    fn images() -> Vec<Value> {
        vec![
            json!({ "Id": "sha256:hbnew", "RepoTags": ["homebridge/homebridge:latest"], "RepoDigests": ["homebridge/homebridge@sha256:n"] }),
            json!({ "Id": "sha256:hbprev", "RepoTags": [], "RepoDigests": ["homebridge/homebridge@sha256:p"] }),
            json!({ "Id": "sha256:hbold", "RepoTags": [], "RepoDigests": ["homebridge/homebridge@sha256:o"] }),
            json!({ "Id": "sha256:oznuold", "RepoTags": ["<none>:<none>"], "RepoDigests": ["oznu/homebridge@sha256:z"] }),
            json!({ "Id": "sha256:ghcr", "RepoTags": null, "RepoDigests": ["ghcr.io/homebridge/homebridge@sha256:g"] }),
            json!({ "Id": "sha256:otherprev", "RepoTags": ["otherpkg/php:8.5-previous"], "RepoDigests": [] }),
            json!({ "Id": "sha256:otherbuild", "RepoTags": [], "RepoDigests": [] }),
            json!({ "Id": "sha256:otherbase", "RepoTags": [], "RepoDigests": ["php@sha256:b"] }),
            json!({ "Id": "sha256:othertag", "RepoTags": ["alpine:3"], "RepoDigests": ["alpine@sha256:a"] }),
            json!({ "Id": "sha256:mixed", "RepoTags": [], "RepoDigests": ["homebridge/homebridge@sha256:m", "php@sha256:m"] }),
            json!({ "Id": "sha256:custom", "RepoTags": [], "RepoDigests": ["registry.local:5000/hb@sha256:c"] }),
            json!({ "Id": "sha256:customtag", "RepoTags": ["registry.local:5000/hb:2"], "RepoDigests": [] }),
        ]
    }

    fn targets(v: &[Leftover]) -> Vec<&str> {
        v.iter().map(|l| l.target.as_str()).collect()
    }

    fn set(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// The running container uses the new image, the backup the previous one, and the instance names `latest`.
    fn after_upgrade() -> (HashSet<String>, HashSet<String>) {
        (set(&["sha256:hbnew", "sha256:hbprev"]), set(&["homebridge/homebridge:latest"]))
    }

    #[test]
    fn only_unused_homebridge_images_go() {
        let (used, protected) = after_upgrade();
        let gone = leftovers(&images(), &used, &protected, &[]);
        assert_eq!(targets(&gone), ["sha256:hbold", "sha256:oznuold", "sha256:ghcr"]);
        assert_eq!(gone[0].label, "homebridge/homebridge (hbold)");
    }

    #[test]
    fn other_packages_images_stay() {
        let gone = leftovers(&images(), &HashSet::new(), &HashSet::new(), &[]);
        let t = targets(&gone);
        for keep in ["sha256:otherprev", "otherpkg/php:8.5-previous", "sha256:otherbuild", "sha256:otherbase", "alpine:3", "sha256:mixed"] {
            assert!(!t.contains(&keep), "{keep} must stay");
        }
        assert!(!t.iter().any(|t| t.starts_with("php@") || t.starts_with("registry.local")), "{t:?}");
    }

    #[test]
    fn a_name_an_instance_uses_stays_even_when_no_container_runs_it() {
        // An upgrade that was rolled back: `latest` points at the new image that no container uses yet.
        let used = set(&["sha256:hbprev"]);
        let gone = leftovers(&images(), &used, &set(&["homebridge/homebridge:latest"]), &[]);
        assert!(!targets(&gone).contains(&"homebridge/homebridge:latest"));
        // Nothing names it any more (the last instance was removed): it goes.
        let gone = leftovers(&images(), &used, &HashSet::new(), &[]);
        assert!(targets(&gone).contains(&"homebridge/homebridge:latest"));
    }

    #[test]
    fn the_old_name_goes_after_a_switch_to_another_image() {
        // oznu/homebridge never moves its tag again: after the switch its image keeps the name.
        let imgs = vec![
            json!({ "Id": "sha256:oz", "RepoTags": ["oznu/homebridge:latest"], "RepoDigests": ["oznu/homebridge@sha256:z"] }),
            json!({ "Id": "sha256:hb", "RepoTags": ["homebridge/homebridge:latest"], "RepoDigests": ["homebridge/homebridge@sha256:h"] }),
        ];
        let protected = set(&["homebridge/homebridge:latest"]);
        // While the backup still uses it, it stays.
        assert!(leftovers(&imgs, &set(&["sha256:hb", "sha256:oz"]), &protected, &[]).is_empty());
        let gone = leftovers(&imgs, &set(&["sha256:hb"]), &protected, &[]);
        assert_eq!(targets(&gone), ["oznu/homebridge:latest"]);
        // Another instance still names it.
        assert!(leftovers(&imgs, &set(&["sha256:hb"]), &set(&["homebridge/homebridge:latest", "oznu/homebridge:latest"]), &[]).is_empty());
    }

    #[test]
    fn a_custom_image_goes_only_when_this_task_let_go_of_it() {
        let released = [
            Released { id: "sha256:custom".into(), reference: "registry.local:5000/hb:1".into() },
            Released { id: "sha256:customtag".into(), reference: "registry.local:5000/hb:2".into() },
            Released { id: "sha256:otherbase".into(), reference: "php:8".into() },
        ];
        let used = set(&["sha256:otherbase"]);
        let gone = leftovers(&images(), &used, &HashSet::new(), &released);
        let t = targets(&gone);
        assert!(t.contains(&"sha256:custom"), "{t:?}");
        assert!(t.contains(&"registry.local:5000/hb:2"), "{t:?}");
        assert!(!t.contains(&"sha256:otherbase"), "an image in use stays");
        assert!(!t.contains(&"otherpkg/php:8.5-previous"));
        // The name now points at another image than the one let go of (downloaded again since): it stays.
        let moved = [Released { id: "sha256:elsewhere".into(), reference: "registry.local:5000/hb:2".into() }];
        assert!(!targets(&leftovers(&images(), &used, &HashSet::new(), &moved)).contains(&"registry.local:5000/hb:2"));
        // An instance names it.
        assert!(
            !targets(&leftovers(&images(), &used, &set(&["registry.local:5000/hb:2"]), &released)).contains(&"registry.local:5000/hb:2")
        );
        let only_id = leftovers(
            &[json!({ "Id": "sha256:abcdef0123456789", "RepoTags": [] })],
            &HashSet::new(),
            &HashSet::new(),
            &[Released { id: "sha256:abcdef0123456789".into(), reference: String::new() }],
        );
        assert_eq!(only_id[0].label, "abcdef012345");
    }

    #[test]
    fn names_are_compared_the_way_docker_writes_them() {
        assert_eq!(canonical("docker.io/library/busybox"), "busybox:latest");
        assert_eq!(canonical("homebridge/homebridge"), "homebridge/homebridge:latest");
        assert_eq!(canonical("index.docker.io/homebridge/homebridge:beta"), "homebridge/homebridge:beta");
        assert_eq!(canonical("registry.local:5000/hb:2"), "registry.local:5000/hb:2");
        let imgs = vec![json!({ "Id": "sha256:bb", "RepoTags": ["busybox:latest"], "RepoDigests": [] })];
        let released = [Released { id: "sha256:bb".into(), reference: "docker.io/library/busybox:latest".into() }];
        assert_eq!(targets(&leftovers(&imgs, &HashSet::new(), &HashSet::new(), &released)), ["busybox:latest"]);
        let protected: HashSet<String> = [canonical("docker.io/library/busybox")].into();
        assert!(leftovers(&imgs, &HashSet::new(), &protected, &released).is_empty());
    }

    #[test]
    fn an_image_in_several_repositories_goes_reference_by_reference() {
        let imgs = vec![json!({
            "Id": "sha256:two",
            "RepoTags": [],
            "RepoDigests": ["homebridge/homebridge@sha256:d", "ghcr.io/homebridge/homebridge@sha256:d"],
        })];
        let gone = leftovers(&imgs, &HashSet::new(), &HashSet::new(), &[]);
        assert_eq!(targets(&gone), ["homebridge/homebridge@sha256:d", "ghcr.io/homebridge/homebridge@sha256:d"]);
        // Several digests of one repository are removed with the id.
        let one = vec![
            json!({ "Id": "sha256:one", "RepoTags": [], "RepoDigests": ["homebridge/homebridge@sha256:a", "homebridge/homebridge@sha256:b"] }),
        ];
        assert_eq!(targets(&leftovers(&one, &HashSet::new(), &HashSet::new(), &[])), ["sha256:one"]);
    }
}
