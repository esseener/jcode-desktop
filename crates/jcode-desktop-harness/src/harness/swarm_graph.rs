//! Local swarm ownership and work dependencies for one selected session.
use super::LiveSession;
use jcode_base::{
    plan::is_active_status,
    todo::{
        TodoItem,
        stages::{lane_id, stage_layout},
    },
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub session: LiveSession,
    pub parent: Option<String>,
    pub dependencies: Vec<String>,
    /// Last measured prompt size as a percentage of the provider context limit.
    pub context: Option<f32>,
}

/// Compare visible worker queues and recent non-report traffic. Todo counts
/// are not effort estimates, and a quiet completion counter need not mean a stall.
pub fn diagnostics(
    nodes: &[Node],
    messages: usize,
    tokens: usize,
    completed: usize,
    elapsed_secs: u64,
) -> Vec<String> {
    let workers: HashMap<_, _> = nodes
        .iter()
        .filter(|n| n.parent.is_some())
        .map(|n| {
            let open = n
                .session
                .todos
                .iter()
                .filter(|t| matches!(t.status.as_str(), "pending" | "in_progress"))
                .count();
            (n.session.session_id.as_str(), (n, open))
        })
        .collect();
    if workers.is_empty() {
        return vec![];
    }

    let mut hints = Vec::new();
    let mut queues = Vec::new();
    let mut dependent = 0;
    let mut high_context = 0;
    for &(node, open) in workers.values() {
        if node.session.running && node.context.is_some_and(|p| p >= 90.0) {
            high_context += 1;
        }
        if open == 0 && !node.session.running {
            continue;
        }
        // Edges survive completion. Don't assume a dependency blocks every
        // todo, or count dependent workers as spare capacity.
        if node.dependencies.iter().any(|id| {
            workers.get(id.as_str()).is_none_or(|(dep, count)| {
                *count > 0 || dep.session.running || dep.session.todos.is_empty()
            })
        }) {
            if open > 0 {
                dependent += 1;
            }
        } else if !node.session.todos.is_empty() {
            queues.push(open);
        }
    }
    if let (Some(&low), Some(&high)) = (queues.iter().min(), queues.iter().max()) {
        if high >= low + 3 && high >= low * 3 {
            hints.push(format!("Uneven load: {high} vs {low} open todos"));
        }
    }
    // Allow startup chatter. Require both a burst and few completions
    // relative to the message count. Large messages lower the burst floor.
    if elapsed_secs >= 20
        && (messages >= 12 || (messages >= 6 && tokens >= 3000))
        && completed <= messages / 10
    {
        hints.push(format!(
            "High traffic: {messages} msgs, todos done: {completed} in {elapsed_secs}s"
        ));
    }
    if dependent > 0 {
        hints.push(format!(
            "Workers with open todos and dependencies: {dependent}"
        ));
    }
    if high_context > 0 && hints.len() < 3 {
        hints.push(format!("Active workers at ≥90% context: {high_context}"));
    }
    hints
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Swarm {
    updated_at_unix_ms: u64,
    coordinator_session_id: Option<String>,
    members: Vec<Member>,
    plan: Option<Plan>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Member {
    session_id: String,
    report_back_to_session_id: Option<String>,
    task_label: Option<String>,
    status: String,
    working_dir: Option<String>,
    is_headless: bool,
}

#[derive(Deserialize)]
struct Plan {
    items: Vec<Task>,
}

#[derive(Deserialize)]
struct Task {
    id: String,
    assigned_to: Option<String>,
    #[serde(default)]
    blocked_by: Vec<String>,
    #[serde(default)]
    status: String,
}

#[derive(Deserialize)]
struct Measurement {
    session_id: String,
    context_tokens: u64,
    context_limit: u64,
}

fn read<T: serde::de::DeserializeOwned>(path: impl AsRef<Path>) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn context(state: &Path, id: &str) -> Option<f32> {
    let usage: Measurement = read(state.join("session-telemetry").join(format!("{id}.json")))?;
    (usage.session_id == id && usage.context_limit > 0).then(|| {
        (100.0 * usage.context_tokens as f64 / usage.context_limit as f64).min(100.0) as f32
    })
}

fn local(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && !super::remote::is_remote(id)
}

/// One entry of `swarm-traffic.json` as written by
/// `jcode_base::swarm_traffic`: a timestamp plus delivery metadata only.
#[derive(Deserialize)]
struct TrafficEntry {
    flight: jcode_base::swarm_traffic::Flight,
}

/// Cached parse of `swarm-traffic.json`, keyed by the file's
/// `(len, modified)` metadata. The graph poll rescans on a timer; when the
/// feed is untouched this lets `snapshot_in` reuse the parsed entries
/// instead of re-reading and re-parsing the whole JSON file every round
/// (the unchanged case is the empty-increment fast path).
struct TrafficCacheEntry {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    entries: Arc<Vec<TrafficEntry>>,
}

fn traffic_cache() -> &'static Mutex<Option<TrafficCacheEntry>> {
    static CACHE: OnceLock<Mutex<Option<TrafficCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn traffic_entries(home: &Path) -> Arc<Vec<TrafficEntry>> {
    let path = home.join("swarm-traffic.json");
    let metadata = fs::metadata(&path).ok();
    let len = metadata.as_ref().map(|meta| meta.len());
    let modified = metadata.as_ref().and_then(|meta| meta.modified().ok());
    {
        let cache = traffic_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = cache.as_ref()
            && entry.path == path
            && Some(entry.len) == len
            && entry.modified == modified
        {
            return Arc::clone(&entry.entries);
        }
    }
    let entries: Arc<Vec<TrafficEntry>> = Arc::new(read(&path).unwrap_or_default());
    if let Some(len) = len {
        let mut cache = traffic_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *cache = Some(TrafficCacheEntry {
            path,
            len,
            modified,
            entries: Arc::clone(&entries),
        });
    }
    entries
}

/// Whether walking up the ownership chain from `start` reaches `target`.
/// Used to reject a historical edge that would close a cycle.
fn reaches(owners: &HashMap<&str, &str>, start: &str, target: &str) -> bool {
    let mut seen = HashSet::new();
    let mut current = Some(start);
    while let Some(id) = current {
        if id == target {
            return true;
        }
        if !seen.insert(id) {
            return false;
        }
        current = owners.get(id).copied();
    }
    false
}

/// Record one ownership link unless it is a self-pair, duplicates an
/// existing owner, or would close a cycle.
fn record_parent<'a>(
    owners: &mut HashMap<&'a str, &'a str>,
    children: &mut HashMap<&'a str, Vec<&'a str>>,
    child: &'a str,
    parent: &'a str,
) {
    if child == parent || owners.contains_key(child) || reaches(owners, parent, child) {
        return;
    }
    owners.insert(child, parent);
    let workers = children.entry(parent).or_default();
    if !workers.contains(&child) {
        workers.push(child);
    }
}

/// Include the selected session and its entire ownership component, even
/// when workers have finished and their presence markers have disappeared.
pub fn snapshot(session_id: &str) -> Vec<Node> {
    let Some(home) = super::jcode_home() else {
        return Vec::new();
    };
    let presence = jcode_base::session::session_presence()
        .into_iter()
        .map(|p| (p.session_id, p.streaming))
        .collect();
    snapshot_in(
        session_id,
        &home,
        &jcode_base::storage::durable_state_dir(),
        &presence,
    )
}

fn snapshot_in(
    session_id: &str,
    home: &Path,
    state: &Path,
    presence: &HashMap<String, bool>,
) -> Vec<Node> {
    if !local(session_id) {
        return vec![];
    }
    let mut files: Vec<_> = fs::read_dir(state.join("swarm"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let mut swarms: Vec<Swarm> = files.into_iter().filter_map(read).collect();
    swarms.sort_by_key(|s| s.updated_at_unix_ms);
    // Sessions can move between swarms. Only their newest record counts.
    let mut members = HashMap::new();
    for swarm in &swarms {
        for m in &swarm.members {
            if local(&m.session_id) {
                members.insert(m.session_id.as_str(), (m, swarm));
            }
        }
    }
    let mut owners = HashMap::new();
    let mut children = HashMap::<_, Vec<_>>::new();
    for (&id, &(m, swarm)) in &members {
        let parent = m.report_back_to_session_id.as_deref().or_else(|| {
            if m.is_headless {
                swarm.coordinator_session_id.as_deref()
            } else {
                None
            }
        });
        if let Some(parent) = parent.filter(|&p| p != id && local(p)) {
            owners.insert(id, parent);
            children.entry(parent).or_default().push(id);
        }
    }
    // Historical fallback: the daemon deletes `state/swarm/*.json` once a
    // worker finishes, so a finished swarm would collapse to the selected
    // session alone. The traffic feed (bounded, delivery metadata only)
    // remembers who reported to whom, so rebuild those parent links from
    // `swarm-traffic.json` alone. Reports name the parent exactly; plain
    // messages only extend a root that is already connected (usually the
    // coordinator dispatching work), which cannot invent a sibling parent.
    let traffic_cache_hit = traffic_entries(home);
    let traffic: &[TrafficEntry] = &traffic_cache_hit;
    for entry in traffic {
        let flight = &entry.flight;
        if flight.report && local(&flight.from) && local(&flight.to) && flight.from != flight.to {
            record_parent(&mut owners, &mut children, &flight.from, &flight.to);
        }
    }
    for entry in traffic {
        let flight = &entry.flight;
        if flight.report || !local(&flight.from) || !local(&flight.to) {
            continue;
        }
        // A dispatch edge: the already-connected root side parents the
        // still-unowned side. The selected session is never given a parent
        // from a plain message, and non-root senders are ignored.
        for (index, (child, parent)) in [
            (flight.to.as_str(), flight.from.as_str()),
            (flight.from.as_str(), flight.to.as_str()),
        ]
        .into_iter()
        .enumerate()
        {
            if child != session_id
                && !owners.contains_key(child)
                && !owners.contains_key(parent)
                && (owners.values().any(|&owner| owner == parent)
                    || (index == 0 && parent == session_id))
            {
                record_parent(&mut owners, &mut children, child, parent);
                break;
            }
        }
    }
    // Traverse both directions: opening a worker includes its siblings too.
    let mut parents = BTreeMap::new();
    let mut pending = vec![session_id];
    while let Some(id) = pending.pop() {
        let parent = owners.get(id).copied();
        if parents.insert(id, parent).is_some() {
            continue;
        }
        pending.extend(parent);
        if let Some(workers) = children.get(id) {
            pending.extend(workers);
        }
    }
    let selected = parents.keys().map(|&id| {
        let running = presence.get(id).copied().unwrap_or_else(|| {
            members
                .get(id)
                .is_some_and(|(m, _)| is_active_status(&m.status))
        });
        (id.to_owned(), running)
    });
    let mut nodes = BTreeMap::new();
    for mut session in super::live_sessions_from(home, selected) {
        let (&id, &parent) = parents.get_key_value(session.session_id.as_str()).unwrap();
        if let Some((m, _)) = members.get(id) {
            if let Some(label) = m.task_label.as_ref().filter(|s| !s.trim().is_empty()) {
                session.title.clone_from(label);
            }
            session.working_dir = session.working_dir.or_else(|| m.working_dir.clone());
        }
        nodes.insert(
            id,
            Node {
                session,
                parent: parent.map(str::to_owned),
                dependencies: vec![],
                context: context(state, id),
            },
        );
    }
    let leads: HashSet<_> = parents.values().flatten().copied().collect();
    for lead in leads {
        let todos: Vec<TodoItem> =
            read(home.join("todos").join(format!("{lead}.json"))).unwrap_or_default();
        let plan = members
            .get(lead)
            .map(|(_, s)| *s)
            .or_else(|| {
                swarms
                    .iter()
                    .rev()
                    .find(|s| s.coordinator_session_id.as_deref() == Some(lead))
            })
            .and_then(|s| s.plan.as_ref());
        for (worker, dependencies) in edges(&todos, plan) {
            if parents.get(worker) != Some(&Some(lead)) {
                continue;
            }
            if let Some(node) = nodes.get_mut(worker) {
                node.dependencies.extend(
                    dependencies
                        .into_iter()
                        .filter(|&id| id != worker && parents.contains_key(id))
                        .map(str::to_owned),
                );
                node.dependencies.sort();
                node.dependencies.dedup();
            }
        }
    }
    nodes.into_values().collect()
}

// Persisted plan blockers are task IDs (usually lane IDs), not session IDs.
// Reconstruct barriers from assigned todos when a plan has not yet been written.
fn edges<'a>(todos: &'a [TodoItem], plan: Option<&'a Plan>) -> HashMap<&'a str, Vec<&'a str>> {
    let mut owners = HashMap::new();
    let mut blockers = HashMap::new();
    let tasks: Vec<_> = todos.iter().filter(|t| t.status != "cancelled").collect();
    let mut previous = Vec::new();
    for stage in stage_layout(&tasks) {
        let mut current = Vec::new();
        for lane in stage.lanes {
            let first = tasks[lane.items[0]];
            let id = lane_id(first);
            if let Some(worker) = lane
                .items
                .iter()
                .find_map(|&i| tasks[i].assigned_to.as_deref())
            {
                owners.insert(id.clone(), worker);
                for &i in &lane.items {
                    owners.insert(tasks[i].id.clone(), worker);
                }
            }
            let mut deps = first.lane_after.clone().unwrap_or_else(|| previous.clone());
            for i in lane.items {
                deps.extend(tasks[i].blocked_by.iter().cloned());
            }
            blockers.insert(id.clone(), deps);
            current.push(id);
        }
        previous = current;
    }
    for task in plan
        .into_iter()
        .flat_map(|p| &p.items)
        .filter(|t| t.status != "cancelled")
    {
        if let Some(worker) = task.assigned_to.as_deref() {
            owners.insert(task.id.clone(), worker);
        }
        blockers.insert(task.id.clone(), task.blocked_by.clone());
    }
    let mut result = HashMap::<_, Vec<_>>::new();
    for (id, deps) in blockers {
        if let Some(&worker) = owners.get(&id) {
            result
                .entry(worker)
                .or_default()
                .extend(deps.iter().filter_map(|d| owners.get(d).copied()));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn worker(id: &str, open: usize) -> Node {
        Node {
            session: LiveSession {
                session_id: id.into(),
                title: id.into(),
                working_dir: None,
                running: true,
                todos: vec![
                    super::super::UnfinishedTodo {
                        content: id.into(),
                        status: "pending".into(),
                        group: None
                    };
                    open
                ],
                model: None,
                provider: None,
                effort: None,
            },
            parent: Some("lead".into()),
            dependencies: vec![],
            context: None,
        }
    }

    #[test]
    fn balanced_workers_ignore_coordinator_and_startup_chatter() {
        let mut lead = worker("lead", 20);
        lead.parent = None;
        lead.context = Some(99.0);
        let nodes = [lead, worker("a", 2), worker("b", 2)];
        assert!(diagnostics(&nodes, 18, 5000, 0, 5).is_empty());
        assert!(diagnostics(&nodes, 18, 5000, 5, 60).is_empty());
        assert_eq!(
            diagnostics(&nodes, 18, 500, 1, 45),
            ["High traffic: 18 msgs, todos done: 1 in 45s"]
        );
        assert_eq!(diagnostics(&nodes, 6, 4000, 0, 30).len(), 1);
    }

    #[test]
    fn dependent_queues_are_not_spare_capacity() {
        let mut nodes = vec![worker("a", 7), worker("b", 1)];
        nodes[1].dependencies.push("a".into());
        assert_eq!(
            diagnostics(&nodes, 0, 0, 0, 60),
            ["Workers with open todos and dependencies: 1"]
        );
        nodes.push(worker("c", 2));
        nodes[0].context = Some(92.0);
        let hints = diagnostics(&nodes, 16, 100, 0, 60);
        assert_eq!(hints.len(), 3);
        assert_eq!(hints[0], "Uneven load: 7 vs 2 open todos");
        assert!(
            diagnostics(&nodes, 0, 0, 0, 60)
                .iter()
                .any(|h| h.contains("context"))
        );
        nodes[0].session.running = false;
        for t in &mut nodes[0].session.todos {
            t.status = "completed".into();
        }
        assert!(diagnostics(&nodes, 0, 0, 0, 60).is_empty());
    }

    #[test]
    fn live_lead_includes_headless_workers_with_plan_todos_and_measured_context() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        for path in ["swarm", "todos", "session-telemetry"] {
            fs::create_dir(home.join(path)).unwrap();
        }
        fs::write(home.join("swarm/team.json"),json!({
            "coordinator_session_id":"lead",
            "members":[{"session_id":"a","report_back_to_session_id":"lead","task_label":"Parser","status":"running"},
            {"session_id":"b","is_headless":true,"status":"ready"},
            {"session_id":"old","is_headless":true,"status":"completed"},
            {"session_id":"../bad","is_headless":true}],
            "plan":{"items":[{"id":"first","assigned_to":"a"},{"id":"second","assigned_to":"b","blocked_by":["first","first","second","unknown"]}]}
        }).to_string()).unwrap();
        fs::write(
            home.join("todos/a.json"),
            r#"[{"content":"parse","status":"completed"}]"#,
        )
        .unwrap();
        fs::write(
            home.join("session-telemetry/a.json"),
            r#"{"session_id":"a","context_tokens":3,"context_limit":8}"#,
        )
        .unwrap();
        fs::write(
            home.join("session-telemetry/b.json"),
            r#"{"session_id":"b","context_tokens":4,"context_limit":0}"#,
        )
        .unwrap();
        let presence = HashMap::from([("lead".to_string(), true)]);
        let nodes = snapshot_in("b", home, home, &presence);
        assert_eq!(nodes.len(), 4);
        assert_eq!(nodes, snapshot_in("lead", home, home, &presence));
        let node = |id: &str| nodes.iter().find(|n| n.session.session_id == id).unwrap();
        assert_eq!(node("a").session.title, "Parser");
        assert!(node("a").session.running);
        assert_eq!(node("a").session.completed_todos(), 1);
        assert_eq!(node("a").context, Some(37.5));
        assert_eq!(node("b").context, None);
        assert_eq!(node("b").dependencies, ["a"]);
        assert_eq!(node("b").parent.as_deref(), Some("lead"));
        assert_eq!(node("lead").parent, None);
        assert!(!node("old").session.running);
        let solo = snapshot_in("solo", home, home, &presence);
        assert_eq!(solo.len(), 1);
        assert_eq!(solo[0].session.session_id, "solo");
        assert!(snapshot_in("../bad", home, home, &presence).is_empty());
    }

    #[test]
    fn finished_swarm_is_rebuilt_from_traffic_history() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        for path in ["swarm", "todos", "session-telemetry"] {
            fs::create_dir(home.join(path)).unwrap();
        }
        // No swarm/*.json survive a finished worker; only the bounded
        // traffic feed remembers who reported to whom.
        let flight = |id: &str, from: &str, to: &str, report: bool| {
            json!({"at": 0, "flight": {"id": id, "from": from, "to": to,
                "report": report, "estimated_tokens": 16}})
        };
        fs::write(
            home.join("swarm-traffic.json"),
            json!([
                flight("1", "worker1", "lead", true),
                flight("2", "worker1", "lead", true),
                flight("3", "lead", "worker2", false),
                flight("4", "lead", "worker1", true),
                flight("5", "../bad", "lead", true),
                flight("6", "worker1", "worker3", false),
            ])
            .to_string(),
        )
        .unwrap();
        let presence = HashMap::new();
        let nodes = snapshot_in("lead", home, home, &presence);
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes, snapshot_in("worker1", home, home, &presence));
        let node = |id: &str| nodes.iter().find(|n| n.session.session_id == id).unwrap();
        assert_eq!(node("worker1").parent.as_deref(), Some("lead"));
        assert_eq!(node("worker2").parent.as_deref(), Some("lead"));
        assert_eq!(node("lead").parent, None);
        assert!(nodes.iter().all(|n| n.session.session_id != "worker3"));
    }

    #[test]
    fn traffic_entries_reuse_parse_until_metadata_changes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let flight = |id: &str| {
            json!([{"at": 0, "flight": {"id": id, "from": "a", "to": "b",
                "report": false, "estimated_tokens": 1}}])
        };
        fs::write(home.join("swarm-traffic.json"), flight("1").to_string()).unwrap();
        let first = traffic_entries(home);
        assert_eq!(first.len(), 1);
        // Unchanged (len, modified): the same parsed Arc is handed back
        // without re-reading the file.
        let second = traffic_entries(home);
        assert!(Arc::ptr_eq(&first, &second));
        // A longer rewrite changes the metadata key and forces a reparse.
        fs::write(
            home.join("swarm-traffic.json"),
            flight("longer-id").to_string(),
        )
        .unwrap();
        let third = traffic_entries(home);
        assert!(!Arc::ptr_eq(&first, &third));
        assert_eq!(third[0].flight.id, "longer-id");
    }

    #[test]
    fn barriers_follow_phase_appearance_and_explicit_todos_replace_them() {
        let todo = |id: &str, stage: u32| -> TodoItem {
            serde_json::from_value(json!({"id":id,"stage":stage,"content":id,"priority":"high","status":"pending","assigned_to":format!("worker_{id}")})).unwrap()
        };
        let mut todos = [todo("a", 8), todo("b", 8), todo("c", 1), todo("d", 1)];
        todos[3].lane_after = Some(vec!["a".into()]);
        let result = edges(&todos, None);
        assert_eq!(result["worker_c"], ["worker_a", "worker_b"]);
        assert_eq!(result["worker_d"], ["worker_a"]);
        todos[0].status = "completed".into();
        let result = edges(&todos, None);
        assert_eq!(result["worker_c"], ["worker_a", "worker_b"]);
        assert_eq!(result["worker_d"], ["worker_a"]);
    }
}
