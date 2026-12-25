//! One predicted frame. The next input poll either confirms it or restores
//! the last committed boundary before running with the new input.
use super::*;
use std::collections::HashMap;
use std::sync::atomic::Ordering;

pub(super) struct Prediction {
    input: InputState,
    cpu: Cpu,
    devices: Vec<u8>,
    files: HashMap<u32, services::fs::OpenFile>,
    gpu: zakuro_gpu::state::GpuState,
    cheats: Vec<cheats::Cheat>,
    frames: u64,
    deadlines: [u64; 3],
    history: [u32; HISTORY_LENGTH],
    index: usize,
    instructions: [u64; 2],
    debug_len: usize,
    errors: usize,
    black: bool,
    pub(super) swaps: u64,
}

impl System {
    pub(crate) fn speculating(&self) -> bool {
        self.prediction.is_some()
    }

    pub(crate) fn abort_speculation(&mut self) {
        debug_assert!(self.speculating());
        self.prediction_aborted = true;
        self.broke = true; // also stops a native block returning from an in-place SVC
    }

    /// Called only after committed sound has been drained, before presentation.
    pub fn predict_frame(&mut self) -> Result<bool, String> {
        if self.speculating()
            || self.clip.is_some()
            || self.rewind.is_some()
            || self.exited
            || self.broke
            || self.room.is_some()
            || self.guest_refresh_rate() != 60
            || self.gpu.interpolates()
            || self.keyboard_request().is_some()
            || (self.services.mic.is_sampling() && self.microphone.is_some())
            || services::cam::active(self)
            || !self.services.dsp.output.is_empty()
        {
            return Ok(false);
        }
        let devices = postcard::to_allocvec(&(&self.kernel, &self.services, &self.services.dlp_client))
            .map_err(|e| e.to_string())?;
        if let Err(error) = self.gpu.checkpoint_memory(&mut GuestMemory {
            memory: &mut self.memory,
            linear_base: self.kernel.linear_base,
            writes: 0,
        }) {
            log::debug!("Skipping run-ahead after GPU readback failed: {error}");
            return Ok(false);
        }
        self.prediction = Some(Box::new(Prediction {
            input: self.services.hid.input,
            cpu: self.cpu.clone(),
            devices,
            files: self.services.fs.files.clone(),
            gpu: self.gpu.save_state(),
            cheats: self.cheats.clone(),
            frames: self.frames,
            deadlines: [
                self.next_frame_boundary,
                self.next_audio_frame,
                self.next_preempt,
            ],
            history: self.history,
            index: self.history_index,
            instructions: [self.interpreted_instructions, self.recompiled_instructions],
            debug_len: self.debug_output.len(),
            errors: self.fatal_errors.len(),
            black: self.lcd_force_black,
            swaps: 0,
        }));
        self.memory.begin_speculation();
        let hints = self.hints.take();
        let outcome = self.run_frame();
        self.hints = hints;
        if self.prediction_aborted || outcome != FrameOutcome::Completed {
            self.discard_prediction()?;
            return Ok(false);
        }
        Ok(true)
    }

    /// Advances exactly one authoritative frame, even when the predicted
    /// picture was already presented. Only its committed audio is consumed.
    pub fn advance_frame(&mut self, input: InputState) -> Result<(FrameOutcome, u64), String> {
        if self.clip.is_some() {
            let advanced = self.advance_clip(input);
            self.saving_after_frame();
            return Ok(advanced);
        }
        if self.prediction.as_ref().is_some_and(|p| p.input == input) {
            let prediction = self.prediction.take().unwrap();
            self.memory.commit_speculation();
            GAME_FRAMES.fetch_add(prediction.swaps, Ordering::Relaxed);
            if self.frames.is_multiple_of(hints::SAVE_EVERY) {
                if let Some(hints) = &mut self.hints {
                    hints.save();
                }
            }
            self.saving_after_frame();
            return Ok((
                FrameOutcome::Completed,
                self.cpu.cycles.saturating_sub(prediction.cpu.cycles),
            ));
        }
        self.discard_prediction()?;
        self.before_rewindable(input);
        self.set_input(input);
        let before = self.cpu.cycles;
        let started = self.rewind.is_some().then(std::time::Instant::now);
        let outcome = self.run_frame();
        if let Some(started) = started {
            self.after_rewindable(started.elapsed());
        }
        self.saving_after_frame();
        Ok((outcome, self.cpu.cycles.saturating_sub(before)))
    }

    pub fn discard_prediction(&mut self) -> Result<(), String> {
        let Some(p) = self.prediction.take() else {
            return Ok(());
        };
        self.prediction_aborted = false;
        self.memory.rollback_speculation();
        let (kernel, mut services, dlp_client): (Kernel, ServiceState, _) = postcard::from_bytes(&p.devices)
            .map_err(|e| format!("Run-ahead restore failed: {e}"))?;
        services.dlp_client = dlp_client;
        services.fs.user_dir = std::mem::take(&mut self.services.fs.user_dir);
        services.fs.files = p.files;
        services.hid.input = p.input;
        // These host objects are excluded from serialization. Their service
        // calls abort prediction before they can change.
        std::mem::swap(&mut services.nfc, &mut self.services.nfc);
        std::mem::swap(&mut services.dsp.aac, &mut self.services.dsp.aac);
        self.kernel = kernel;
        self.services = services;
        self.cpu = p.cpu;
        self.gpu.load_state(&p.gpu)?;
        self.grown = [None, None, None];
        self.showing = [None, None, None];
        self.pacing = Pacing::default();
        self.idle_interrupted(false);
        self.idle = idle::IdleLoops::new(self.config.skip_idle_loops);
        self.spin = spin::SpinLoops::new(self.config.skip_idle_loops);
        self.cheats = p.cheats;
        self.frames = p.frames;
        [
            self.next_frame_boundary,
            self.next_audio_frame,
            self.next_preempt,
        ] = p.deadlines;
        self.history = p.history;
        self.history_index = p.index;
        [self.interpreted_instructions, self.recompiled_instructions] = p.instructions;
        self.debug_output.truncate(p.debug_len);
        self.fatal_errors.truncate(p.errors);
        self.lcd_force_black = p.black;
        self.exited = false;
        self.broke = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternating_input_and_discards_keep_the_guest_clock_in_step() {
        let mut s = System::new(Config::default());
        let input = InputState::default();
        s.advance_frame(input).unwrap();
        s.take_audio();
        let start = s.cpu.cycles;
        for tick in 1..=600 {
            assert!(s.predict_frame().unwrap());
            if tick % 17 == 0 {
                s.discard_prediction().unwrap();
            }
            let next = InputState {
                touch: (tick % 4 < 2).then_some((30, 70)),
                ..input
            };
            assert_eq!(s.advance_frame(next).unwrap(), (FrameOutcome::Completed, CYCLES_PER_FRAME));
            assert_eq!(s.frames, tick + 1);
            assert_eq!(s.cpu.cycles, start + tick * CYCLES_PER_FRAME);
            assert_eq!(s.services.hid.input, next);
            s.take_audio();
        }
    }

    #[test]
    fn commits_once_or_replays_changed_input_and_drops_future_sound() {
        let mut s = System::new(Config::default());
        let input = InputState::default();
        s.advance_frame(input).unwrap();
        s.take_audio();
        assert!(s.predict_frame().unwrap());
        assert_eq!(s.frames, 2);
        s.services.dsp.output.push([1, 2]);
        assert_eq!(
            s.advance_frame(input).unwrap(),
            (FrameOutcome::Completed, CYCLES_PER_FRAME)
        );
        assert_eq!(s.frames, 2);
        assert_eq!(s.take_audio().last(), Some(&[1, 2]));
        assert!(s.predict_frame().unwrap());
        s.services.dsp.output.push([3, 4]);
        let changed = InputState {
            touch: Some((1, 2)),
            ..input
        };
        s.advance_frame(changed).unwrap();
        assert_eq!(s.frames, 3);
        assert_eq!(s.services.hid.input, changed);
        assert!(!s.take_audio().contains(&[3, 4]));
        assert!(s.predict_frame().unwrap());
        s.discard_prediction().unwrap();
        assert_eq!(s.frames, 3);
        s.set_guest_refresh_rate(120);
        assert!(!s.predict_frame().unwrap());
    }
}
