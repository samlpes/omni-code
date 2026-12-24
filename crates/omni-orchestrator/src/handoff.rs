//! The first message for an agent that takes over another agent's task.

use omni_core::{AgentEvent, Task};
use std::collections::VecDeque;

const START: &str = "You are taking over this task from another AI agent";
const FILES: &str = "\n\n## Files changed so far\n";
const TALK: &str = "\n\n## What happened so far (oldest parts may be missing)\n";
const END: &str = "\n\n## Now\n";
const MAX_TALK: usize = 12_000;
const MAX_ENTRY: usize = 2_000;
const MAX_FILES: usize = 100;

/// Describes the task and what `events`, the other agent's session, did.
pub fn message(task: &Task, from: &str, events: &[AgentEvent]) -> String {
    let mut task_text = task.title.clone();
    let prompt = task.prompt.trim();
    if !prompt.is_empty() && prompt != task.title {
        task_text = format!("{task_text}\n{prompt}");
    }
    let talk = talk(events, prompt, &task.title);
    let talk = if talk.is_empty() {
        "(nothing yet)".into()
    } else {
        talk
    };
    let files = files(events);
    let files = if files.is_empty() {
        String::new()
    } else {
        format!("{FILES}{}", files.join("\n"))
    };
    format!(
        "{START} ({from}), which had to stop. Its file changes are already in this folder.\
         \n\n## Task\n{task_text}{files}{TALK}{talk}{END}\
         Look at the current state of the files first, then finish what is still open. \
         Do not redo finished work."
    )
}

/// Every file the task's agents reported as changed, in order.
fn files(events: &[AgentEvent]) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    let mut add = |path: &str| {
        let line = format!("- {path}");
        if files.len() < MAX_FILES && !files.contains(&line) {
            files.push(line);
        }
    };
    for e in events {
        match e {
            AgentEvent::FileEdit { path, .. } => add(path),
            AgentEvent::User { text } if text.starts_with(START) => {
                let before = text.split_once(TALK).map_or("", |(b, _)| b);
                let listed = before.rsplit_once(FILES).map_or("", |(_, l)| l);
                listed
                    .lines()
                    .filter_map(|l| l.strip_prefix("- "))
                    .for_each(&mut add);
            }
            _ => {}
        }
    }
    files
}

fn talk(events: &[AgentEvent], prompt: &str, title: &str) -> String {
    let mut entries = VecDeque::new();
    let mut size = 0;
    for (i, e) in events.iter().enumerate().rev() {
        let entry = match e {
            AgentEvent::User { text } if i == 0 && (text == prompt || text == title) => continue,
            // This agent had taken over itself: pass on what it was told.
            AgentEvent::User { text } if text.starts_with(START) => {
                let told = text.split_once(TALK).map_or("", |(_, t)| t);
                told.rsplit_once(END).map_or(told, |(t, _)| t).to_owned()
            }
            AgentEvent::User { text } => format!("User: {}", clip(text, MAX_ENTRY)),
            AgentEvent::Text { text, .. } if !text.trim().is_empty() => {
                format!("Agent: {}", clip(text.trim(), MAX_ENTRY))
            }
            AgentEvent::ToolCall { name, input, .. } => {
                let arg = ["command", "file_path", "path", "pattern", "query", "url"]
                    .iter()
                    .find_map(|k| input.get(k)?.as_str())
                    .unwrap_or("");
                format!("Used {name} {}", clip(arg, 200))
            }
            AgentEvent::FileEdit { path, .. } => format!("Edited {path}"),
            _ => continue,
        };
        let left = MAX_TALK - size;
        if entry.len() > left {
            entries.push_front(tail(&entry, left).to_owned());
            break;
        }
        size += entry.len();
        entries.push_front(entry);
    }
    Vec::from(entries).join("\n").trim().to_owned()
}

pub(crate) fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let end = (0..=max).rev().find(|&i| s.is_char_boundary(i));
    format!("{}…", &s[..end.unwrap_or(0)])
}

/// The last `max` bytes at most.
fn tail(s: &str, max: usize) -> &str {
    let start = (s.len() - max..=s.len()).find(|&i| s.is_char_boundary(i));
    &s[start.unwrap_or(s.len())..]
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::{Isolation, ProjectId, TaskId, TaskStatus, now};

    fn task() -> Task {
        Task {
            id: TaskId::new(),
            project_id: ProjectId::new(),
            parent_id: None,
            kind: Default::default(),
            title: "Greeting".into(),
            prompt: "Add a greeting".into(),
            provider: None,
            isolation: Isolation::InPlace,
            status: TaskStatus::Running,
            base_commit: None,
            target_branch: None,
            created_at: now(),
            updated_at: now(),
        }
    }

    fn user(text: &str) -> AgentEvent {
        AgentEvent::User { text: text.into() }
    }

    fn text(text: &str) -> AgentEvent {
        AgentEvent::Text {
            text: text.into(),
            delta: false,
        }
    }

    #[test]
    fn tells_the_task_and_the_story_once() {
        let events = [
            user("Add a greeting"),
            AgentEvent::ToolCall {
                call_id: "1".into(),
                name: "Write".into(),
                input: serde_json::json!({"file_path": "a.txt", "content": "long"}),
            },
            AgentEvent::FileEdit {
                path: "a.txt".into(),
                diff: None,
            },
            text("Created a.txt"),
            user("Now in French"),
        ];
        let first = message(&task(), "Claude Code", &events);
        assert_eq!(first.matches("Add a greeting").count(), 1);
        assert!(first.contains("(Claude Code)"));
        assert!(
            first.contains(
                "Used Write a.txt\nEdited a.txt\nAgent: Created a.txt\nUser: Now in French"
            ),
            "{first}"
        );

        // A second takeover keeps the whole story without nesting.
        let second = message(&task(), "Kimi", &[user(&first), text("Bonjour")]);
        assert_eq!(second.matches(START).count(), 1);
        assert!(second.contains("## Files changed so far\n- a.txt\n\n"));
        assert_eq!(second.matches("Add a greeting").count(), 1);
        assert!(
            second.contains("User: Now in French\nAgent: Bonjour\n\n## Now"),
            "{second}"
        );
    }

    #[test]
    fn keeps_the_latest_part_of_a_long_story() {
        let mut events = vec![user("é".repeat(5_000).as_str()); 20];
        events.push(text("the end"));
        let m = message(&task(), "Codex", &events);
        assert!(m.len() < MAX_TALK + 1_000);
        assert!(m.contains("Agent: the end"));
        assert!(message(&task(), "Codex", &[]).contains("(nothing yet)"));
    }
}
