use crate::model::AgentState;
use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::{Rng, SeedableRng};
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

/// Deadpan 1990s corporate office-slave chatter for floating agent speech bubbles.
/// Inspired by Office Space, The Matrix, Fight Club, Being John Malkovich, Dilbert,
/// Seinfeld, Glengarry Glen Ross, Joe Versus the Volcano, American Psycho, Brazil,
/// Clockwatchers, The Office, Severance, and classic 1990s cubicle life.
pub const OFFICE_CHATTER: &[&str] = &[
    // Office Space
    "Did anyone get the memo about the new cover sheets for the TPS reports?",
    "I submitted the TPS report. Apparently the new cover sheet was mandatory.",
    "Received my third reminder about the TPS report cover sheet. Morale holds steady.",
    "Has anyone seen my red Swingline stapler? Accounting swears they returned it.",
    "They switched us to Boston staplers. They bind up almost as much as the old ones.",
    "I currently report to eight different managers. None of them agree on Friday.",
    "If I make one small mistake, eight separate supervisors will gently circle back.",
    "Someone in Accounting just asked if I have a case of the Mondays.",
    "It is Wednesday, yet telemetry still indicates a severe case of the Mondays.",
    "Management asked if I could come in on Saturday. It was phrased as a question.",
    "Good news: Saturday overtime has been reclassified as a team-building opportunity.",
    "The hallway printer says PC Load Letter again. Nobody knows what that means.",
    "I am one paper jam away from escorting the laser printer into an open field.",
    "Facilities mentioned relocating my desk to Storage B. Again.",
    "HR says they fixed the payroll glitch. I have not been formally notified.",
    "I was told I could listen to the radio at a reasonable volume between nine and eleven.",
    "HR informed me that fifteen pieces of flair is merely the minimum baseline.",
    "Two consultants named Bob asked what I do here. I showed them a spreadsheet.",
    "I would not say I have been missing work, Bob. That would be inaccurate.",
    "In any given week, I probably do about fifteen minutes of real, actual work.",
    "The ratio of people to birthday cake in the break room was unacceptable again.",
    "Someone in Product pitched a Jump to Conclusions mat during morning standup.",
    "Corporate accounts payable, Nina speaking. Just a moment.",
    // The Matrix (1999 cubicle farm)
    "My supervisor says I have a problem with authority. I filed that under Q3 feedback.",
    "The window washers outside look significantly happier than anyone on this floor.",
    "I believe the cubicle maze expanded overnight. Row four now loops back to Payroll.",
    "A courier dropped off a Nokia phone at my desk. I logged it with Facilities.",
    "Someone on the landline told me to crawl onto the ledge. I put them on hold.",
    "Either I am trapped in a simulated cubicle farm, or Q4 planning started early.",
    // Fight Club (1999 corporate drone)
    "Nothing feels quite real anymore. Everything is a copy of a copy of a copy.",
    "I am wearing a cornflower blue tie today. Leadership considers this bold.",
    "My job is to apply the formula. If the cost is lower, we do not issue a recall.",
    "With corporate insomnia, you are never really asleep and never really awake.",
    // Being John Malkovich (Floor 7 1/2)
    "The ceiling on floor seven and a half is low, but the overhead savings are real.",
    "Orientation explained why we hunch over on this floor. Apparently it builds character.",
    "Found a small wooden door behind the filing cabinet. Submitted a facilities ticket.",
    // Dilbert & 1990s cubicle engineering
    "Management unveiled a new mission statement. It contains four synergistic paradigms.",
    "I am currently prairie-dogging over the partition to see if the meeting ended.",
    "Our Y2K compliance binder is now heavier than the beige monitor beside it.",
    "The pointy-haired director wants this done yesterday, ideally without budget.",
    "We replaced the token ring cable again. Productivity briefly approached baseline.",
    "Marketing promised a feature we have not invented yet. Engineering is thrilled.",
    // Seinfeld (1990s office episodes)
    "I have been transferring documents into the Penske file all morning. Very promising.",
    "Pro tip: if you look visibly annoyed at your monitor, people assume you are busy.",
    "Someone called asking for Vandelay Industries. I transferred them to Legal.",
    "I cleared a small napping space under the desk. Purely for ergonomic testing.",
    // Glengarry Glen Ross
    "Sales taped a note to the carafe reminding everyone that coffee is for closers.",
    "Second prize this quarter is a set of steak knives. Third prize is a performance plan.",
    "Always be closing. Unless IT is rebooting the mail server again.",
    // Joe Versus the Volcano
    "The fluorescent tube overhead has been flickering since April. It builds character.",
    "Four years under these buzzing fluorescents and my soul feels lightly toasted.",
    // American Psycho
    "Look at the subtle off-white coloring on the new memo. It even has a watermark.",
    "Accounting upgraded their business cards to Silian Rail. I am visibly rattled.",
    // Brazil / Severance / The Office / Clockwatchers
    "Form 27B stroke 6 was rejected because I signed in blue ink instead of black.",
    "My outie probably assumes I spend all day doing something deeply meaningful.",
    "Qualifying for the quarterly waffle party requires zero unresolved objections.",
    "Someone put my stapler in gelatin again. I have opened a ticket with Facilities.",
    "The temp badge stopped opening the supply closet. I am taking this personally.",
    // Classic 1990s office-slave culture
    "Someone microwaved fish in the break room. Facilities declared a soft lockdown.",
    "Saving this spreadsheet to a floppy disk labeled Q3 Final Final Two.",
    "My Windows 95 pipes screensaver has better direction than this roadmap.",
    "Per my previous interoffice memo, I am circling back to circle back.",
    "Casual Friday permits khakis, provided they convey an appropriate level of deference.",
    "The thermostat is locked at 64 degrees to preserve mainframe and morale.",
    "Lotus Notes froze mid-sentence. Honestly, it improved the tone of my reply.",
    "I degaussed my CRT monitor for emotional relief. The beige looks slightly warmer.",
    "A mandatory fun committee meeting is scheduled during lunch. Attendance is tracked.",
    "My ergonomic wrist rest request has been escalated to the vice president of synergy.",
    "Password written on a yellow sticky note under the keyboard, per standard protocol.",
    "Fax transmission failed on page nineteen of twenty. Beginning the ritual anew.",
    "Toner is low, so my quarterly goals are fading into existential gray.",
    "HR sent a wellness pamphlet suggesting we breathe during unpaid overtime.",
    "Management replaced the annual bonus with a laminated certificate of appreciation.",
    "The vending machine ate my last dollar. I am adding it to the Q4 risk register.",
    "I have been copied on a reply-all chain that began before I was hired.",
    "The dot-matrix printer is screaming down the hall. Sounds like payroll is running.",
    "Another brown-bag lunch seminar on doing more with less. Mostly less.",
    "Someone left a passive-aggressive note on the fridge. Penmanship was exemplary.",
];

/// Shuffle-bag deck for non-repeating random deadpan office chatter.
#[derive(Debug, Clone)]
pub struct OfficeChatterDeck {
    rng: StdRng,
    order: Vec<usize>,
    cursor: usize,
    last_idx: Option<usize>,
}

impl Default for OfficeChatterDeck {
    fn default() -> Self {
        Self::new()
    }
}

impl OfficeChatterDeck {
    /// Create a freshly shuffled chatter deck seeded from OS randomness.
    pub fn new() -> Self {
        let mut seed_rng = rand::rng();
        let seed: u64 = seed_rng.random();
        Self::from_seed(seed)
    }

    /// Create a deterministically shuffled chatter deck (useful for reproducible tests).
    pub fn from_seed(seed: u64) -> Self {
        let mut deck = Self {
            rng: StdRng::seed_from_u64(seed),
            order: (0..OFFICE_CHATTER.len()).collect(),
            cursor: 0,
            last_idx: None,
        };
        deck.reshuffle();
        deck
    }

    fn reshuffle(&mut self) {
        self.order.shuffle(&mut self.rng);
        // Never repeat the previous cycle's final line as the first line of the new cycle.
        if self.order.len() > 1
            && let Some(prev) = self.last_idx
            && self.order[0] == prev
        {
            let last = self.order.len() - 1;
            self.order.swap(0, last);
        }
        self.cursor = 0;
    }

    /// Pop the next non-repeating deadpan office chatter line, reshuffling once exhausted.
    pub fn next_line(&mut self) -> &'static str {
        if self.cursor >= self.order.len() {
            self.reshuffle();
        }
        let idx = self.order[self.cursor];
        self.cursor += 1;
        self.last_idx = Some(idx);
        OFFICE_CHATTER[idx]
    }

    /// Return a uniformly sampled duration in `[min_secs, max_secs]`.
    pub fn next_interval_secs(&mut self, min_secs: f32, max_secs: f32) -> f32 {
        let lo = min_secs.min(max_secs);
        let hi = min_secs.max(max_secs);
        if (hi - lo).abs() < f32::EPSILON {
            return lo;
        }
        self.rng.random_range(lo..=hi)
    }

    /// Pick a random index in `0..len` (returns `None` when `len == 0`).
    pub fn pick_index(&mut self, len: usize) -> Option<usize> {
        if len == 0 {
            None
        } else {
            Some(self.rng.random_range(0..len))
        }
    }
}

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

/// Deterministic lookup into the deadpan 1990s office chatter pool.
pub fn pick_office_chatter(seed: usize) -> &'static str {
    OFFICE_CHATTER[seed % OFFICE_CHATTER.len()]
}

/// Recommended floating speech-bubble display duration in seconds, scaled gently by length.
pub fn chatter_bubble_ttl(text: &str) -> f32 {
    (3.2 + text.len() as f32 * 0.035).clamp(4.6, 6.4)
}

pub fn pick_coffee_departure_line(seed: usize) -> &'static str {
    pick_office_chatter(seed.wrapping_mul(17).wrapping_add(3))
}

pub fn pick_coffee_brew_line(seed: usize) -> &'static str {
    pick_office_chatter(seed.wrapping_mul(19).wrapping_add(11))
}

pub fn pick_coffee_got_line(seed: usize) -> &'static str {
    pick_office_chatter(seed.wrapping_mul(23).wrapping_add(29))
}

pub fn pick_coffee_interrupt_line(seed: usize) -> &'static str {
    pick_office_chatter(seed.wrapping_mul(29).wrapping_add(41))
}

pub fn pick_coffee_return_line(seed: usize) -> &'static str {
    pick_office_chatter(seed.wrapping_mul(31).wrapping_add(53))
}

pub fn pick_coffee_return_empty_line(seed: usize) -> &'static str {
    pick_office_chatter(seed.wrapping_mul(37).wrapping_add(67))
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

    #[test]
    fn office_chatter_pool_is_rich_unique_bubble_sized_and_not_coffee_narration() {
        assert!(
            OFFICE_CHATTER.len() >= 60,
            "expected at least 60 deadpan office chatter lines, got {}",
            OFFICE_CHATTER.len()
        );
        let mut seen = HashSet::new();
        let mut has_tps = false;
        let mut has_stapler = false;
        let mut has_printer = false;

        for &line in OFFICE_CHATTER {
            let trimmed = line.trim();
            assert!(!trimmed.is_empty(), "chatter line must not be empty");
            assert_eq!(trimmed, line, "chatter line must not have outer whitespace: {line:?}");
            assert!(
                line.len() <= 110,
                "chatter line too long for compact 2-4 line bubble ({} chars): {line:?}",
                line.len()
            );
            assert!(seen.insert(line), "duplicate office chatter line: {line:?}");

            // Ensure old coffee-run status narration is completely replaced.
            assert!(!line.contains("Heading to the break room"));
            assert!(!line.contains("Compliance Roast"));
            assert!(!line.contains("Returned to workstation"));

            if line.contains("TPS") {
                has_tps = true;
            }
            if line.to_ascii_lowercase().contains("stapler") {
                has_stapler = true;
            }
            if line.contains("PC Load Letter") {
                has_printer = true;
            }
        }
        assert!(has_tps, "expected TPS report chatter reference");
        assert!(has_stapler, "expected stapler chatter reference");
        assert!(has_printer, "expected PC Load Letter chatter reference");
    }

    #[test]
    fn office_chatter_deck_exhausts_pool_without_repeats_and_never_repeats_across_reshuffle() {
        let mut deck = OfficeChatterDeck::from_seed(42);
        let n = OFFICE_CHATTER.len();

        let first_pass: Vec<&'static str> = (0..n).map(|_| deck.next_line()).collect();
        let unique_first: HashSet<&str> = first_pass.iter().copied().collect();
        assert_eq!(
            unique_first.len(),
            n,
            "first pass must yield every unique chatter line once before repeating"
        );

        let last_of_first = *first_pass.last().unwrap();
        let first_of_second = deck.next_line();
        assert_ne!(
            last_of_first, first_of_second,
            "reshuffle boundary must never repeat the immediately preceding line"
        );

        let mut other_deck = OfficeChatterDeck::from_seed(9999);
        let other_pass: Vec<&'static str> = (0..n).map(|_| other_deck.next_line()).collect();
        assert_ne!(
            first_pass, other_pass,
            "distinct seeds should produce distinct randomized chatter orders"
        );
    }
}
