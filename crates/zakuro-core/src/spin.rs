use crate::kernel::svc::SYSTEM_TICK_COST;
use crate::kernel::thread::ThreadId;
use crate::recompiled::{self, Core, Sandbox};
use crate::{System, HISTORY_LENGTH, PREEMPT_INTERVAL};

const MOST_SVCS: usize = 16;
const FEWEST_TURNS: u64 = 4;
const ROUGHLY: u64 = 16;
const RETRY: u64 = 8192;
const MOST_RETRY: u64 = 2 * 1024 * 1024;

pub struct SpinLoops {
    next_try: u64,
    failed: Option<(ThreadId, u32, usize)>,
    retry: u64,
    learned: Option<Box<Learned>>,
    sandbox: Option<Box<Sandbox>>,
    wants_tick: bool,
    pub skipped: u64,
    pub turns: u64,
}

impl SpinLoops {
    pub fn new(on: bool) -> SpinLoops {
        let on = on && std::env::var("ZAKURO_SPIN").map_or(true, |value| value != "0");
        SpinLoops { next_try: if on { 0 } else { u64::MAX }, failed: None, retry: 0, learned: None, sandbox: None, wants_tick: false, skipped: 0, turns: 0 }
    }

    pub(crate) fn forget(&mut self) {
        self.learned = None;
        self.failed = None;
        self.retry = 0;
        if self.next_try != u64::MAX {
            self.next_try = 0;
        }
    }

    #[inline(always)]
    pub(crate) fn due(&self, tick: u64) -> bool {
        tick >= self.next_try
    }

    pub(crate) fn wants_tick(&mut self) -> bool {
        std::mem::take(&mut self.wants_tick)
    }
}

#[derive(PartialEq, Eq)]
struct Turn {
    svcs: Vec<(u32, u64, u32)>,
    cost: u64,
    written: Vec<(u32, recompiled::Bytes)>,
}

struct Learned {
    thread: ThreadId,
    thumb: bool,
    regs: [u32; 16],
    constant: u16,
    turn: Turn,
    instructions: u64,
    mutex: Option<u32>,
    same_until: u64,
    other_from: Option<u64>,
}

pub(crate) struct Skipped {
    pub cycles: u64,
    pub instructions: u64,
    pub svcs: u64,
}

enum Tried {
    Skipped(Skipped),
    Past(u64),
    Next,
    Failed,
    Nothing,
}

impl System {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spin_skip(
        &mut self,
        core: &Core,
        tick: u64,
        at: u32,
        period: usize,
        event: Option<u64>,
        deadline: Option<u64>,
        library: &recompiled::Library,
    ) -> Option<Skipped> {
        if self.memory.logging_writes() {
            return None;
        }
        let tried = self.try_spin_skip(core, tick, at, period, event, deadline, library);
        let thread = self.kernel.current_thread;
        let this = thread.map(|thread| (thread, at, period));
        match tried {
            Tried::Skipped(skipped) => {
                if self.spin.failed == this {
                    (self.spin.failed, self.spin.retry) = (None, 0);
                }
                return Some(skipped);
            }
            Tried::Past(past) => self.spin.next_try = past,
            Tried::Next => self.spin.wants_tick = true,
            Tried::Failed => {
                self.spin.retry = if self.spin.failed == this { (self.spin.retry * 2).min(MOST_RETRY) } else { RETRY };
                self.spin.failed = this;
                self.spin.next_try = tick + self.spin.retry;
            }
            Tried::Nothing => {}
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn try_spin_skip(
        &mut self,
        core: &Core,
        tick: u64,
        at: u32,
        period: usize,
        event: Option<u64>,
        deadline: Option<u64>,
        library: &recompiled::Library,
    ) -> Tried {
        let Some(thread) = self.kernel.current_thread else { return Tried::Nothing };
        let after = tick + SYSTEM_TICK_COST;
        if !self.plain_in_place(after, at, event, deadline, library) || !self.kernel.quiet_pass(after) {
            return Tried::Nothing;
        }
        let Some(quiet) = self.kernel.quiet_until() else { return Tried::Nothing };
        let horizon = [event, deadline].into_iter().flatten().fold(quiet.min(self.next_frame_boundary).min(self.next_audio_frame), u64::min);
        if self.spin.learned.as_ref().is_some_and(|learned| horizon.saturating_sub(after) / learned.turn.cost < FEWEST_TURNS + 2) {
            return Tried::Past(horizon);
        }
        if self.spin.learned.as_ref().is_some_and(|learned| self.learned_turn_at(learned, thread, period).is_some_and(|phase| phase != 0)) {
            return Tried::Next;
        }
        let known = self.spin.learned.take().filter(|learned| self.still_learned(learned, thread, core, period));
        let mut learned = match known {
            Some(learned) => learned,
            None => match self.learn_turn(library, thread, core, tick, period) {
                Some(learned) => learned,
                None => return Tried::Failed,
            },
        };
        let turns = self.turns_to_skip(library, &mut learned, core, tick, horizon);
        let cost = learned.turn.cost;
        let after = tick + turns * cost + SYSTEM_TICK_COST;
        let skipped = (turns >= FEWEST_TURNS && self.plain_in_place(after, at, event, deadline, library))
            .then(|| self.skip_turns(&learned, tick, turns));
        let past = learned.other_from.map_or(horizon, |other| other.max(tick + cost).min(horizon));
        self.spin.learned = Some(learned);
        match skipped {
            Some(skipped) => Tried::Skipped(skipped),
            None => Tried::Past(past),
        }
    }

    #[inline]
    pub(crate) fn spin_period(&self, at: u32) -> Option<usize> {
        let entry = |back: usize| self.history[(self.history_index + 2 * HISTORY_LENGTH - 1 - back) % HISTORY_LENGTH];
        (1..=MOST_SVCS).find(|&period| entry(period - 1) == at && (period..HISTORY_LENGTH).all(|back| entry(back) == entry(back - period)))
    }

    #[inline]
    pub(crate) fn history_repeats(&self) -> bool {
        let entry = |back: usize| self.history[(self.history_index + 2 * HISTORY_LENGTH - 1 - back) % HISTORY_LENGTH];
        (1..=MOST_SVCS).any(|period| (period..HISTORY_LENGTH).all(|back| entry(back) == entry(back - period)))
    }

    fn learned_turn_at(&self, learned: &Learned, thread: ThreadId, period: usize) -> Option<usize> {
        let entry = |back: usize| self.history[(self.history_index + 2 * HISTORY_LENGTH - 1 - back) % HISTORY_LENGTH];
        let svcs = &learned.turn.svcs;
        (learned.thread == thread && svcs.len() == period)
            .then(|| (0..period).find(|&phase| (0..period).all(|index| entry(period - 1 - index) == svcs[(phase + index) % period].0)))
            .flatten()
    }

    fn still_learned(&self, learned: &Learned, thread: ThreadId, core: &Core, period: usize) -> bool {
        learned.thumb == core.thumb()
            && self.learned_turn_at(learned, thread, period) == Some(0)
            && (0..16).all(|index| learned.constant & (1 << index) == 0 || core.r[index] == learned.regs[index])
    }

    fn learn_turn(&mut self, library: &recompiled::Library, thread: ThreadId, core: &Core, tick: u64, period: usize) -> Option<Box<Learned>> {
        self.memory.log_all_writes();
        let learned = self.learn_on_the_side(library, thread, core, tick, period);
        self.put_back();
        self.memory.stop_logging_writes();
        learned
    }

    fn learn_on_the_side(&mut self, library: &recompiled::Library, thread: ThreadId, core: &Core, tick: u64, period: usize) -> Option<Box<Learned>> {
        let mut mutex = None;
        let (first, after_first) = self.turn_on_the_side(library, core, tick, period, &mut mutex)?;
        let next = tick + first.cost;
        let (second, after_second) = self.turn_on_the_side(library, &after_first, next, period, &mut mutex)?;
        let both = self.changed_on_the_side();
        self.put_back();
        let (alone, after_alone) = self.turn_on_the_side(library, core, next, period, &mut mutex)?;
        let alone_changed = self.changed_on_the_side();
        let same_way = (&first.svcs, first.cost) == (&second.svcs, second.cost) && first == alone;
        if !same_way || after_alone != after_second || alone_changed != both {
            return None;
        }
        let constant = (0..16).filter(|&index| core.r[index] == after_first.r[index] && core.r[index] == after_second.r[index]);
        let ticks = first.svcs.iter().filter(|&&(_, _, number)| number == 0x28).count() as u64;
        Some(Box::new(Learned {
            thread,
            thumb: core.thumb(),
            regs: core.r,
            constant: constant.fold(0u16, |mask, index| mask | 1 << index),
            instructions: first.cost - ticks * SYSTEM_TICK_COST,
            turn: first,
            mutex,
            same_until: next,
            other_from: None,
        }))
    }

    fn goes_the_same(&mut self, library: &recompiled::Library, learned: &Learned, core: &Core, tick: u64) -> bool {
        let mut mutex = learned.mutex;
        self.memory.log_all_writes();
        let turn = self.turn_on_the_side(library, core, tick, learned.turn.svcs.len(), &mut mutex);
        self.put_back();
        self.memory.stop_logging_writes();
        turn.is_some_and(|(turn, _)| turn == learned.turn) && mutex == learned.mutex
    }

    fn turn_on_the_side(
        &mut self,
        library: &recompiled::Library,
        core: &Core,
        tick: u64,
        period: usize,
        mutex: &mut Option<u32>,
    ) -> Option<(Turn, Core)> {
        let mut sandbox = self.spin.sandbox.take().unwrap_or_else(|| Box::new(Sandbox::new()));
        let system: *mut System = self;
        let ran = unsafe { library.run_on_the_side(system, &mut sandbox, core, tick, period, mutex) };
        let written = sandbox.written(&self.memory);
        self.spin.sandbox = Some(sandbox);
        let side = ran?;
        Some((Turn { svcs: side.svcs, cost: side.cost, written }, side.end))
    }

    fn changed_on_the_side(&mut self) -> Vec<(u32, u8)> {
        self.spin.sandbox.as_ref().map_or_else(Vec::new, |sandbox| sandbox.changed(&mut self.memory))
    }

    fn put_back(&mut self) {
        if let Some(sandbox) = &mut self.spin.sandbox {
            sandbox.put_back(&mut self.memory);
        }
    }

    fn turns_to_skip(&mut self, library: &recompiled::Library, learned: &mut Learned, core: &Core, tick: u64, horizon: u64) -> u64 {
        let cost = learned.turn.cost;
        let start = |turn: u64| tick + turn * cost;
        let most = (horizon.saturating_sub(tick + SYSTEM_TICK_COST + 1) / cost).saturating_sub(1);
        if most < FEWEST_TURNS {
            return most;
        }
        if learned.other_from.is_some_and(|other| tick >= other) {
            (learned.same_until, learned.other_from) = (0, None);
        }
        let same = if learned.same_until >= tick { (learned.same_until - tick) / cost + 1 } else { 0 };
        if most < same {
            return most;
        }
        if learned.other_from.is_some() {
            return same.saturating_sub(1);
        }
        if self.goes_the_same(library, learned, core, start(most)) {
            learned.same_until = start(most);
            return most;
        }
        let (mut same_turns, mut other) = (same, most);
        while other > same_turns + ROUGHLY {
            let middle = same_turns + (other - same_turns) / 2;
            if self.goes_the_same(library, learned, core, start(middle)) {
                same_turns = middle + 1;
            } else {
                other = middle;
            }
        }
        if same_turns > 0 {
            learned.same_until = learned.same_until.max(start(same_turns - 1));
        }
        learned.other_from = Some(start(other));
        same_turns.saturating_sub(1)
    }

    fn skip_turns(&mut self, learned: &Learned, tick: u64, turns: u64) -> Skipped {
        let turn = &learned.turn;
        let period = turn.svcs.len() as u64;
        let notes = turns * period;
        let noted = notes.min(HISTORY_LENGTH as u64);
        self.history_index = (self.history_index + ((notes - noted) % HISTORY_LENGTH as u64) as usize) % HISTORY_LENGTH;
        for note in notes - noted..notes {
            self.note_plain(turn.svcs[(note % period) as usize].0);
        }
        let after = |at: u64, index: usize| {
            let (_, offset, number) = turn.svcs[index];
            tick + at * turn.cost + offset + if number == 0x28 { SYSTEM_TICK_COST } else { 0 }
        };
        loop {
            let next = self.next_preempt;
            let first = (next.saturating_sub(tick) / turn.cost).saturating_sub(1);
            let found = (first..first + 3).flat_map(|at| (0..period as usize).map(move |index| (at, index))).find(|&(at, index)| after(at, index) >= next);
            match found {
                Some((at, index)) if at < turns => self.next_preempt = after(at, index) + PREEMPT_INTERVAL,
                _ => break,
            }
        }
        let cycles = turns * turn.cost;
        self.spin.skipped += cycles;
        self.spin.turns += turns;
        Skipped { cycles, instructions: turns * learned.instructions, svcs: notes }
    }
}
