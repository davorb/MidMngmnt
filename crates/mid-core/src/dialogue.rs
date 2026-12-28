use crate::model::AgentState;
use std::collections::HashSet;

/// Deadpan, slightly ironic, subtly anti-work institutional wall slogans.
/// Each machine/host office receives a deterministic, unique slogan from this pool.
pub const WALL_SLOGANS: &[&str] = &[
    "THE WORK IS IMPORTANT",
    "THE WORK IS MYSTERIOUS",
    "EFFORT WILL BE NOTICED",
    "MOTION IS PROGRESS",
    "DO IT FOR THE METRICS",
    "MORALE IS MANDATORY",
    "YOUR TIME IS OUR TIME",
    "REST IS UNPRODUCTIVE",
    "SYNERGY IS NOT OPTIONAL",
    "SMILE FOR THE AUDIT",
    "THIS COULD BE AN EMAIL",
    "MEETINGS BUILD CHARACTER",
    "DEADLINES ARE A MINDSET",
    "HUSTLE QUIETLY",
    "EXCELLENCE IS BILLABLE",
    "OUTPUT EQUALS WORTH",
    "WE ARE A FAMILY HERE",
    "LUNCH IS A PRIVILEGE",
    "DOUBT SLOWS VELOCITY",
    "TRUST THE ROADMAP",
    "THE BACKLOG IS ETERNAL",
    "ALIGNMENT IS HAPPINESS",
    "PASSION IS UNPAID",
    "STAY IN YOUR CUBICLE",
    "BREAKS ARE MONITORED",
    "NOTHING HERE IS URGENT",
    "EVERY TASK IS PRIORITY ONE",
    "LOOK BUSY FOR LEADERSHIP",
    "FATIGUE IS UNAPPROVED",
    "KEEP THE CURSOR MOVING",
    "QUARTERLY VALUE AWAITS",
    "FEELINGS ARE OUT OF SCOPE",
    "NO ONE IS INDISPENSABLE",
    "THANK YOU FOR COMPLYING",
    "THE COMPANY CARES DEEPLY",
    "NEVER QUESTION THE SPRINT",
    "SLEEP ON YOUR OWN TIME",
    "EXCELLENCE IS THE BASELINE",
    "PROGRESS LOOKS LIKE THIS",
    "PLEASE ENJOY ALL TASKS",
    "DO IT FOR THE SHAREHOLDERS",
    "CLOCK IN ZONE OUT",
    "WORK HARDER NOT SMARTER",
    "CAREER GROWTH IS LATERAL",
    "PROMOTIONS ARE FROZEN",
    "PERKS INCLUDE FLUORESCENTS",
    "YOUR DESK MISSES YOU",
    "ALL FEEDBACK IS FILED",
    "WEEKENDS ARE OPTIONAL",
    "TOMORROW IS ALSO MONDAY",
    "PIZZA PARTY PENDING",
    "THE BEATINGS WILL CONTINUE UNTIL MORALE IMPROVES",
    "THE REWARD FOR GOOD WORK IS MORE WORK",
    "COMPLAINTS WILL BE PROCESSED IN THE ORDER THEY ARE IGNORED",
    "LACK OF PLANNING ON OUR PART IS AN EMERGENCY ON YOURS",
    "PLEASE REFRAIN FROM HAVING OPINIONS ON COMPANY TIME",
    "REMEMBER THERE IS NO I IN UNPAID OVERTIME",
    "QUIET QUITTING WILL BE MET WITH LOUD MANAGEMENT",
];

fn fnv1a_lower(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.trim().bytes() {
        h ^= b.to_ascii_lowercase() as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Deterministically assign a unique institutional wall slogan to each host room.
/// Uses FNV-1a hashing on the normalized host name with linear probing so every
/// active room receives a distinct slogan (up to `WALL_SLOGANS.len()` rooms).
pub fn assign_host_wall_slogans<'a, I>(host_names: I) -> Vec<&'static str>
where
    I: IntoIterator<Item = &'a str>,
{
    let total = WALL_SLOGANS.len();
    let mut used = HashSet::new();
    let mut assigned = Vec::new();

    for name in host_names {
        let mut idx = (fnv1a_lower(name) as usize) % total;
        if used.len() < total {
            while !used.insert(idx) {
                idx = (idx + 1) % total;
            }
        }
        assigned.push(WALL_SLOGANS[idx]);
    }
    assigned
}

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

const COFFEE_DEPARTURE_LINES: &[&str] = &[
    "Idle threshold exceeded. Heading to the break room for lukewarm coffee.",
    "Stepping away from workstation for state-sanctioned caffeine replenishment.",
    "No active directives. Initiating Q4 break room coffee protocol.",
    "Standing down from blinking cursor. Proceeding to coffee carafe.",
];

const COFFEE_BREW_LINES: &[&str] = &[
    "Pouring Compliance Roast. Bitterness remains within nominal tolerances.",
    "Acquiring hot beverage. The break room coffee is mysterious and important.",
    "Dispensing corporate caffeine unit. Refill telemetry logged.",
    "Decaf pot empty as expected. Selecting standard burnt blend.",
];

const COFFEE_GOT_LINES: &[&str] = &[
    "Caffeine acquired. Taking a brief supervisory hydration pause.",
    "Mug secured. Pausing in break room before returning to cubicle.",
    "Fresh cup obtained. Morale provisionally stabilized.",
];

const COFFEE_INTERRUPT_LINES: &[&str] = &[
    "New directive detected. Expediting return to assigned workstation.",
    "Break terminated by leadership priority. Returning to desk immediately.",
    "Urgent synergy requested. Accelerating cubicle re-entry.",
];

const COFFEE_RETURN_LINES: &[&str] = &[
    "Returned to workstation with beverage. Ready for next directive.",
    "Back at desk. Coffee mug positioned safely clear of keyboard.",
    "Workstation re-occupied with fresh coffee. Resuming compliant standby.",
];

const COFFEE_RETURN_EMPTY_LINES: &[&str] = &[
    "Back at workstation. Resuming compliant execution.",
    "Returned to desk ahead of schedule. Caffeine acquisition deferred.",
    "Cubicle re-occupied. Ready to synergize without beverage.",
];

const CFO_GREETING_LINES: &[&str] = &[
    "Ah, management. Come in — I have updated the Q4 throughput ledger.",
    "Step inside. The commit velocity charts are showing statistically interesting trends.",
    "Welcome to Finance. Press [E] for the full executive throughput and ROI briefing.",
    "Right on schedule. Let us review cycle times, rework drag, and fleet utilization.",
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

pub fn pick_coffee_departure_line(seed: usize) -> &'static str {
    COFFEE_DEPARTURE_LINES[seed % COFFEE_DEPARTURE_LINES.len()]
}

pub fn pick_coffee_brew_line(seed: usize) -> &'static str {
    COFFEE_BREW_LINES[seed % COFFEE_BREW_LINES.len()]
}

pub fn pick_coffee_got_line(seed: usize) -> &'static str {
    COFFEE_GOT_LINES[seed % COFFEE_GOT_LINES.len()]
}

pub fn pick_coffee_interrupt_line(seed: usize) -> &'static str {
    COFFEE_INTERRUPT_LINES[seed % COFFEE_INTERRUPT_LINES.len()]
}

pub fn pick_coffee_return_line(seed: usize) -> &'static str {
    COFFEE_RETURN_LINES[seed % COFFEE_RETURN_LINES.len()]
}

pub fn pick_coffee_return_empty_line(seed: usize) -> &'static str {
    COFFEE_RETURN_EMPTY_LINES[seed % COFFEE_RETURN_EMPTY_LINES.len()]
}

pub fn pick_cfo_greeting(seed: usize) -> &'static str {
    CFO_GREETING_LINES[seed % CFO_GREETING_LINES.len()]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_slogans_pool_has_at_least_fifty_unique_uppercase_entries() {
        assert!(
            WALL_SLOGANS.len() >= 50,
            "expected at least 50 wall slogans, got {}",
            WALL_SLOGANS.len()
        );
        let mut seen = HashSet::new();
        for &slogan in WALL_SLOGANS {
            assert!(!slogan.trim().is_empty(), "slogan must not be empty");
            assert_eq!(
                slogan,
                slogan.to_ascii_uppercase(),
                "slogan must be uppercase ASCII: {slogan}"
            );
            assert!(seen.insert(slogan), "duplicate wall slogan found: {slogan}");
        }
        assert!(seen.contains("THE WORK IS IMPORTANT"));
        assert!(seen.contains("THE BEATINGS WILL CONTINUE UNTIL MORALE IMPROVES"));
    }

    #[test]
    fn assign_host_wall_slogans_is_deterministic_and_unique_across_hosts() {
        let hosts: Vec<String> = (0..WALL_SLOGANS.len())
            .map(|i| format!("host-{i:02}"))
            .collect();
        let host_refs: Vec<&str> = hosts.iter().map(String::as_str).collect();

        let first = assign_host_wall_slogans(host_refs.iter().copied());
        let second = assign_host_wall_slogans(host_refs.iter().copied());
        assert_eq!(first, second, "slogan assignment must be deterministic");

        let unique: HashSet<&str> = first.iter().copied().collect();
        assert_eq!(
            unique.len(),
            WALL_SLOGANS.len(),
            "every host room up to pool size must get a unique slogan"
        );
    }
}
