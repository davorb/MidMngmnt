use crate::model::AgentState;

/// Dry, deadpan 90s corporate-speak nudges sent on `[H] HURRY UP`.
/// Each line is both humorous and an unambiguous, safe prompt for a real AI coding agent.
const HURRY_UP_PROMPTS: &[&str] = &[
    "Management check-in: please provide a brief status update and keep moving on the current task.",
    "Per Q4 productivity alignment, kindly expedite the active deliverable and flag any blockers.",
    "Middle management walk-by: the work is important. Please report progress or proceed with the next step.",
    "Gentle synergy reminder: please summarize where things stand and continue execution.",
    "Quarterly throughput audit in progress. Please prioritize completion of the current objective.",
];

const WORKING_REPLIES: &[&str] = &[
    "Acknowledged. Re-aligning syntax trees for optimal quarterly output.",
    "Copy that. Compiler synergy is currently within acceptable tolerances.",
    "Understood. Continuing deep-focus remediation. Please do not unplug the CRT.",
    "Noted, manager. The deliverables remain mysterious and important.",
    "Affirmative. Escalating keystroke cadence by twelve percent.",
];

const BLOCKED_REPLIES: &[&str] = &[
    "Escalation active. Awaiting managerial clearance before touching production.",
    "Compliance hold engaged. Please inspect my terminal and authorize the next step.",
    "Blocked on aisle four. Form 1099-B requires supervisory sign-off.",
    "Stalled pending human adjudication. The work cannot proceed without your badge.",
];

const IDLE_REPLIES: &[&str] = &[
    "Standing by in full compliance. Awaiting your next directive.",
    "Desk is clear. Ready to synergize upon assignment.",
    "Monitoring the blinking cursor. Assign a task whenever leadership is ready.",
    "Idle and hydrated. The break room coffee remains lukewarm.",
];

const AMBIENT_MEMOS: &[&str] = &[
    "MEMO: The work is mysterious and important.",
    "REMINDER: Unattended CRT monitors will be audited by Facilities.",
    "NOTICE: Waffle party eligibility requires zero unresolved merge conflicts.",
    "FACILITIES: Fluorescent ballast #4 is operating within nominal hum limits.",
    "HR UPDATE: Please keep all existential dread inside your assigned cubicle.",
    "IT DESK: Persistent terminals remain alive even after spiritual departure.",
];

pub fn pick_hurry_up_prompt(seed: usize) -> &'static str {
    HURRY_UP_PROMPTS[seed % HURRY_UP_PROMPTS.len()]
}

pub fn pick_agent_reply(state: AgentState, seed: usize) -> &'static str {
    match state {
        AgentState::Working => WORKING_REPLIES[seed % WORKING_REPLIES.len()],
        AgentState::Blocked => BLOCKED_REPLIES[seed % BLOCKED_REPLIES.len()],
        AgentState::Idle => IDLE_REPLIES[seed % IDLE_REPLIES.len()],
    }
}

pub fn pick_ambient_memo(seed: usize) -> &'static str {
    AMBIENT_MEMOS[seed % AMBIENT_MEMOS.len()]
}

/// Clean deadpan voice acknowledgment for a newly assigned task.
pub fn format_task_ack(codename: &str, task: &str) -> String {
    let trimmed = task.trim();
    let short = if trimmed.len() > 64 {
        format!("{}...", &trimmed[..61])
    } else {
        trimmed.to_string()
    };
    format!(
        "{codename} acknowledges directive: \"{short}\". Initiating compliant execution."
    )
}
