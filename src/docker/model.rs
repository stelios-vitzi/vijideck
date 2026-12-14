//! Container inventory and pure Compose grouping rules. No UI or CLI dependencies.
use crate::table::{Sort, compare_text};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashSet},
};

pub(super) const FORMAT: &str = r#"{"id":{{json .ID}},"name":{{json .Names}},"image":{{json .Image}},"state":{{json .State}},"status":{{json .Status}},"ports":{{json .Ports}},"project":{{json (.Label "com.docker.compose.project")}},"service":{{json (.Label "com.docker.compose.service")}}}"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Container {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) image: String,
    pub(super) state: String,
    pub(super) status: String,
    pub(super) ports: String,
    pub(super) project: String,
    pub(super) service: String,
}

impl Container {
    pub(super) fn active(&self) -> bool {
        matches!(self.state.as_str(), "running" | "restarting" | "paused")
    }

    pub(super) fn startable(&self) -> bool {
        matches!(self.state.as_str(), "created" | "exited")
    }

    fn matches(&self, query: &[&str]) -> bool {
        let text = format!(
            "{} {} {} {} {} {} {}",
            self.id, self.name, self.image, self.status, self.ports, self.project, self.service
        )
        .to_lowercase();
        query.iter().all(|word| text.contains(word))
    }
}

pub(super) fn parse(text: &str) -> Result<Vec<Container>, String> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line)
                .map_err(|error| format!("Invalid Docker response: {error}"))?;
            let get = |key: &str| {
                value[key]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("Docker response is missing {key}"))
            };
            let id = get("id")?;
            if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err("Docker returned an invalid container ID".into());
            }
            Ok(Container {
                id,
                name: get("name")?,
                image: get("image")?,
                state: get("state")?,
                status: get("status")?,
                ports: get("ports")?,
                project: get("project")?,
                service: get("service")?,
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum By {
    #[default]
    Name,
    Image,
    Status,
    Ports,
}

/// The first published port, or the first exposed one.
fn first_port(ports: &str) -> Option<u16> {
    let first = ports.split(',').next()?;
    let port = match first.split_once("->") {
        Some((host, _)) => host.rsplit(':').next()?,
        None => first,
    };
    let digits = port.split(|c: char| !c.is_ascii_digit()).next()?;
    digits.parse().ok()
}

pub(super) struct DisplayRow {
    pub(super) key: String,
    pub(super) name: String,
    pub(super) project: bool,
    pub(super) child: bool,
    pub(super) running: usize,
    pub(super) containers: Vec<Container>,
}

/// Projects come first. Sorting applies to projects, to the containers of each
/// one, and to the containers without a project.
pub(super) fn display_rows(
    containers: &[Container],
    expanded: &HashSet<String>,
    query: &str,
    running_only: bool,
    sort: Sort<By>,
) -> Vec<DisplayRow> {
    let mut groups: BTreeMap<String, Vec<Container>> = BTreeMap::new();
    let mut standalone = Vec::new();
    for container in containers {
        if container.project.is_empty() {
            standalone.push(container.clone());
        } else {
            groups
                .entry(container.project.clone())
                .or_default()
                .push(container.clone());
        }
    }
    let query = query.to_lowercase();
    let terms: Vec<_> = query.split_whitespace().collect();
    let visible = |container: &Container| {
        (!running_only || container.state == "running") && container.matches(&terms)
    };
    let container_row = |container: &Container, child| DisplayRow {
        key: container.id.clone(),
        name: container.name.clone(),
        project: false,
        child,
        running: usize::from(container.state == "running"),
        containers: vec![container.clone()],
    };
    let compare = |a: &Container, b: &Container| {
        let name = a.name.cmp(&b.name).then(a.id.cmp(&b.id));
        let order = match sort.by {
            By::Name => name,
            By::Image => compare_text(&a.image, &b.image),
            By::Status => a.state.cmp(&b.state),
            By::Ports => first_port(&a.ports).cmp(&first_port(&b.ports)),
        };
        sort.apply(order).then(name)
    };
    let mut groups: Vec<_> = groups.into_iter().collect();
    // Projects have no image or ports of their own and stay in name order.
    let running = |members: &[Container]| members.iter().filter(|c| c.state == "running").count();
    groups.sort_by(|(a, first), (b, second)| {
        sort.apply(match sort.by {
            By::Name => a.cmp(b),
            By::Status => running(first).cmp(&running(second)),
            By::Image | By::Ports => Ordering::Equal,
        })
    });
    let mut rows = Vec::new();
    for (project, mut members) in groups {
        members.sort_by(&compare);
        if !members.iter().any(&visible) {
            continue;
        }
        rows.push(DisplayRow {
            key: format!("compose:{project}"),
            name: project.clone(),
            project: true,
            child: false,
            running: running(&members),
            containers: members.clone(),
        });
        if expanded.contains(&project) {
            rows.extend(
                members
                    .iter()
                    .filter(|container| visible(container))
                    .map(|container| container_row(container, true)),
            );
        }
    }
    standalone.sort_by(&compare);
    rows.extend(
        standalone
            .iter()
            .filter(|container| visible(container))
            .map(|container| container_row(container, false)),
    );
    rows
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Action {
    Start,
    Stop,
    Delete,
}

impl Action {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Delete => "Delete",
        }
    }
}

#[derive(Clone)]
pub(super) struct Request {
    pub(super) action: Action,
    pub(super) name: String,
    pub(super) containers: Vec<Container>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compose_and_standalone_and_searches() {
        let row = |project: &str| {
            serde_json::json!({"id": "a".repeat(64), "name":"web-1", "image":"nginx", "state":"running", "status":"Up 2 hours (healthy)", "ports":"0.0.0.0:8080->80/tcp", "project":project, "service":"web"}).to_string()
        };
        let containers = parse(&format!("{}\n{}\n", row("shop"), row(""))).unwrap();
        assert_eq!(containers.len(), 2);
        assert_eq!(containers[0].project, "shop");
        assert!(containers[1].project.is_empty());
        assert!(containers[0].matches(&["shop", "8080", "healthy"]));
        assert!(!containers[1].matches(&["shop"]));
        assert!(containers[0].active());
        assert!(!containers[0].startable());
    }

    #[test]
    fn groups_are_stable_and_actions_keep_hidden_members() {
        let make = |id: char, name: &str, state: &str, project: &str| Container {
            id: id.to_string().repeat(64),
            name: name.into(),
            image: "image".into(),
            state: state.into(),
            status: state.into(),
            ports: String::new(),
            project: project.into(),
            service: String::new(),
        };
        let mut inventory = vec![
            make('a', "web", "running", "shop"),
            make('b', "db", "exited", "shop"),
            make('c', "cache", "running", ""),
        ];
        let expanded = HashSet::from(["shop".into()]);
        let rows = display_rows(&inventory, &expanded, "", false, Sort::default());
        assert_eq!(
            rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["shop", "db", "web", "cache"]
        );
        assert!(rows[1].child);
        let filtered = display_rows(&inventory, &expanded, "web", true, Sort::default());
        assert_eq!(filtered.len(), 2);
        assert_eq!(
            filtered[0].containers.len(),
            2,
            "group actions must include filtered children"
        );
        inventory.reverse();
        assert_eq!(
            display_rows(&inventory, &expanded, "", false, Sort::default())
                .iter()
                .map(|r| &r.key)
                .collect::<Vec<_>>(),
            rows.iter().map(|r| &r.key).collect::<Vec<_>>()
        );
    }

    #[test]
    fn sorting_keeps_containers_under_their_project() {
        let make = |id: char, name: &str, state: &str, ports: &str, project: &str| Container {
            id: id.to_string().repeat(64),
            name: name.into(),
            image: name.into(),
            state: state.into(),
            status: state.into(),
            ports: ports.into(),
            project: project.into(),
            service: String::new(),
        };
        let inventory = [
            make('a', "web", "running", "0.0.0.0:8080->80/tcp", "shop"),
            make('b', "db", "exited", "5432/tcp", "shop"),
            make('c', "mail", "exited", "", "tools"),
            make('d', "cache", "running", "[::]:443->443/tcp", ""),
            make('e', "api", "exited", "127.0.0.1:9000->9000/tcp", ""),
        ];
        let expanded = HashSet::from(["shop".into()]);
        let names = |sort| {
            let rows = display_rows(&inventory, &expanded, "", false, sort);
            rows.into_iter().map(|row| row.name).collect::<Vec<_>>()
        };
        assert_eq!(
            names(Sort::descending(By::Name)),
            ["tools", "shop", "web", "db", "cache", "api"]
        );
        assert_eq!(
            names(Sort::ascending(By::Status)),
            ["tools", "shop", "db", "web", "api", "cache"]
        );
        assert_eq!(
            names(Sort::ascending(By::Ports)),
            ["shop", "db", "web", "tools", "cache", "api"]
        );
    }

    #[test]
    fn rejects_malformed_inventory() {
        assert!(parse("not json").is_err());
        assert!(parse(r#"{"id":"--help"}"#).is_err());
        assert!(parse("").unwrap().is_empty());
    }
}
