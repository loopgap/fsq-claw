//! Bounded simulated voice turns. Audio recognition and playback are external.
//!
//! A caller must serialize turn changes and submission through one `VoiceSession`.
//! Stopping a run and confirming that playback stopped are separate operations.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use claw_api::CommandRequest;
use claw_api::budget::{ByteReservation, TaskBudget};

use crate::facade::{RunAccepted, RuntimeFacade};

/// Hard bounds for one simulated turn.
#[derive(Debug, Clone, Copy)]
pub struct VoiceLimits {
    pub frame_bytes: usize,
    pub buffered_bytes: usize,
    pub frames: usize,
    pub audio_duration: Duration,
    pub text_bytes: usize,
    pub recognition_updates: usize,
}

impl Default for VoiceLimits {
    fn default() -> Self {
        Self {
            frame_bytes: 256 * 1024,
            buffered_bytes: 2 * 1024 * 1024,
            frames: 256,
            audio_duration: Duration::from_secs(30),
            text_bytes: 256 * 1024,
            recognition_updates: 256,
        }
    }
}

impl VoiceLimits {
    fn validate(self) -> Result<Self, VoiceError> {
        let maximum = Self::default();
        if self.frame_bytes == 0
            || self.frame_bytes > maximum.frame_bytes
            || self.buffered_bytes < self.frame_bytes
            || self.buffered_bytes > maximum.buffered_bytes
            || self.frames == 0
            || self.frames > maximum.frames
            || self.audio_duration.is_zero()
            || self.audio_duration > maximum.audio_duration
            || self.text_bytes == 0
            || self.text_bytes > maximum.text_bytes
            || self.recognition_updates == 0
            || self.recognition_updates > maximum.recognition_updates
        {
            return Err(VoiceError::InvalidLimits);
        }
        Ok(self)
    }
}

/// A chunk timestamped against the receiving process's monotonic clock.
#[derive(Debug)]
pub struct VoiceFrame {
    pub turn_id: u64,
    pub sequence: u64,
    pub captured_at: Instant,
    pub expires_at: Instant,
    pub duration: Duration,
    pub bytes: Vec<u8>,
}

/// Audio and its reservation stay together until the actual consumer drops them.
#[derive(Debug)]
pub struct BufferedVoiceFrame {
    frame: VoiceFrame,
    _reservation: ByteReservation,
}

impl BufferedVoiceFrame {
    /// Borrow an unexpired frame while retaining its budget reservation.
    pub fn frame(&self) -> Result<&VoiceFrame, VoiceError> {
        validate_time(self.frame.captured_at, self.frame.expires_at)?;
        Ok(&self.frame)
    }
}

/// One partial or final recognition result; partials never create a command.
#[derive(Debug)]
pub struct Recognition {
    pub turn_id: u64,
    pub sequence: u64,
    pub captured_at: Instant,
    pub expires_at: Instant,
    pub text: String,
    pub final_result: bool,
}

/// Caller-supplied identity for the eventual real runtime request.
#[derive(Debug)]
pub struct VoiceRequestIdentity {
    pub thread_id: String,
    pub request_id: String,
    pub snapshot_fingerprint: String,
    pub agent_id: Option<String>,
}

/// Playback components must each confirm stopping independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopConfirmation {
    Synthesis,
    Sending,
    Buffer,
    Playback,
}

/// A cancelled turn may still have a running Rust task and playing audio.
#[derive(Debug, PartialEq, Eq)]
pub struct InterruptedVoice {
    pub run_id: Option<String>,
    pub playback_stop_required: bool,
}

/// Cancels the same budget without waiting for the session mutex.
#[derive(Debug, Clone)]
pub struct VoiceInterruptHandle {
    turn_id: u64,
    epoch: u64,
    current_epoch: Arc<AtomicU64>,
    budget: TaskBudget,
}

impl VoiceInterruptHandle {
    /// Register interruption before waiting for any in-progress submission.
    pub fn cancel(&self, turn_id: u64) -> bool {
        if turn_id != self.turn_id || self.current_epoch.load(Ordering::Acquire) != self.epoch {
            return false;
        }
        self.budget.cancel();
        let Some(next_epoch) = self.epoch.checked_add(1) else {
            return false;
        };
        self.current_epoch
            .compare_exchange(self.epoch, next_epoch, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

/// Invalid, late, out-of-order or over-budget voice input.
#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    #[error("invalid voice limits")]
    InvalidLimits,
    #[error("turn is missing, stale, or already active")]
    Turn,
    #[error("voice sequence is duplicate or out of order")]
    Sequence,
    #[error("voice input is early, expired, or has an invalid lifetime")]
    Time,
    #[error("voice item or buffer exceeds its limit")]
    Capacity,
    #[error("final recognition is not available or was already submitted")]
    Final,
    #[error("voice turn was interrupted")]
    Interrupted,
    #[error("the previous playback has not acknowledged stopping")]
    PlaybackPending,
    #[error("invalid stop confirmation")]
    Stop,
    #[error("invalid voice command: {0}")]
    Command(String),
    #[error("voice budget: {0}")]
    Budget(String),
    #[error("runtime: {0}")]
    Runtime(String),
}

struct Turn {
    id: u64,
    epoch: u64,
    began_at: Instant,
    budget: TaskBudget,
    next_frame: u64,
    next_recognition: u64,
    total_duration: Duration,
    queued_bytes: usize,
    frames: VecDeque<BufferedVoiceFrame>,
    text: Option<(String, Instant, ByteReservation)>,
    final_result: bool,
    submitted: bool,
    run_id: Option<String>,
}

struct Playback {
    turn_id: u64,
    budget: TaskBudget,
    next_frame: u64,
    total_duration: Duration,
    queued_bytes: usize,
    frames: VecDeque<BufferedVoiceFrame>,
    stopping: bool,
    synthesis_stopped: bool,
    sending_stopped: bool,
    buffer_cleared: bool,
    playback_stopped: bool,
}

/// Serial owner of input, final recognition and simulated playback for a turn.
pub struct VoiceSession {
    limits: VoiceLimits,
    last_turn: Option<u64>,
    epoch: Arc<AtomicU64>,
    current: Option<Turn>,
    playback: Option<Playback>,
}

impl VoiceSession {
    /// Construct a session with positive, explicitly bounded limits.
    pub fn new(limits: VoiceLimits) -> Result<Self, VoiceError> {
        Ok(Self {
            limits: limits.validate()?,
            last_turn: None,
            epoch: Arc::new(AtomicU64::new(0)),
            current: None,
            playback: None,
        })
    }

    /// Return the playback turn, queued frame count, queued bytes and stopping state.
    ///
    /// Frames already handed to a sender are excluded. `None` means no playback
    /// exists, including before submission and after all stop confirmations.
    #[must_use]
    pub fn playback_queue_status(&self) -> Option<(u64, usize, usize, bool)> {
        self.playback.as_ref().map(|playback| {
            (
                playback.turn_id,
                playback.frames.len(),
                playback.queued_bytes,
                playback.stopping,
            )
        })
    }

    /// Begin a strictly newer turn; invalidate the previous turn first.
    pub fn begin_turn(&mut self, turn_id: u64, budget: TaskBudget) -> Result<(), VoiceError> {
        if self.current.is_some() || self.last_turn.is_some_and(|last| turn_id <= last) {
            return Err(VoiceError::Turn);
        }
        let previous = self
            .epoch
            .try_update(Ordering::AcqRel, Ordering::Acquire, |epoch| {
                epoch.checked_add(2).filter(|next| *next < u64::MAX)
            })
            .map_err(|_| VoiceError::Turn)?;
        let epoch = previous + 2;
        self.last_turn = Some(turn_id);
        self.current = Some(Turn {
            id: turn_id,
            epoch,
            began_at: Instant::now(),
            budget,
            next_frame: 0,
            next_recognition: 0,
            total_duration: Duration::ZERO,
            queued_bytes: 0,
            frames: VecDeque::new(),
            text: None,
            final_result: false,
            submitted: false,
            run_id: None,
        });
        Ok(())
    }

    /// Obtain a handle that can interrupt this exact turn without the session lock.
    pub fn interrupt_handle(&self, turn_id: u64) -> Result<VoiceInterruptHandle, VoiceError> {
        let turn = self.current.as_ref().ok_or(VoiceError::Turn)?;
        if turn.id != turn_id || turn.epoch != self.epoch.load(Ordering::Acquire) {
            return Err(VoiceError::Turn);
        }
        Ok(VoiceInterruptHandle {
            turn_id,
            epoch: turn.epoch,
            current_epoch: Arc::clone(&self.epoch),
            budget: turn.budget.clone(),
        })
    }

    /// Queue an ordered, unexpired input chunk under the shared request budget.
    pub fn push_frame(&mut self, frame: VoiceFrame) -> Result<(), VoiceError> {
        let turn = self.current.as_mut().ok_or(VoiceError::Turn)?;
        if frame.turn_id != turn.id || turn.final_result || !turn_is_current(&self.epoch, turn) {
            return Err(VoiceError::Turn);
        }
        if frame.captured_at < turn.began_at {
            return Err(VoiceError::Time);
        }
        let (next, total, bytes, buffered) = queue_frame(
            self.limits,
            &turn.budget,
            turn.next_frame,
            turn.total_duration,
            turn.queued_bytes,
            frame,
        )?;
        turn.next_frame = next;
        turn.total_duration = total;
        turn.queued_bytes = bytes;
        turn.frames.push_back(buffered);
        Ok(())
    }

    /// Transfer a queued input chunk without prematurely releasing its budget.
    pub fn pop_frame(&mut self, turn_id: u64) -> Result<Option<BufferedVoiceFrame>, VoiceError> {
        let turn = self.current.as_mut().ok_or(VoiceError::Turn)?;
        if turn.id != turn_id || !turn_is_current(&self.epoch, turn) {
            return Err(VoiceError::Turn);
        }
        let frame = turn.frames.pop_front();
        if let Some(frame) = &frame {
            turn.queued_bytes -= frame.frame.bytes.len();
            validate_time(frame.frame.captured_at, frame.frame.expires_at)?;
        }
        Ok(frame)
    }

    /// Accept a bounded partial or final result, without executing a tool.
    pub fn recognize(&mut self, result: Recognition) -> Result<(), VoiceError> {
        let turn = self.current.as_mut().ok_or(VoiceError::Turn)?;
        if result.turn_id != turn.id
            || turn.final_result
            || turn.next_frame == 0
            || !turn_is_current(&self.epoch, turn)
        {
            return Err(VoiceError::Turn);
        }
        if result.captured_at < turn.began_at {
            return Err(VoiceError::Time);
        }
        if result.sequence != turn.next_recognition
            || turn.next_recognition >= self.limits.recognition_updates as u64
        {
            return Err(VoiceError::Sequence);
        }
        validate_time(result.captured_at, result.expires_at)?;
        if result.text.len() > self.limits.text_bytes
            || (result.final_result && result.text.trim().is_empty())
        {
            return Err(VoiceError::Capacity);
        }
        turn.budget
            .check_item_bytes(result.text.len())
            .map_err(|error| VoiceError::Budget(error.to_string()))?;
        let reservation = turn
            .budget
            .reserve_bytes(result.text.len())
            .map_err(|error| VoiceError::Budget(error.to_string()))?;
        turn.text = Some((result.text, result.expires_at, reservation));
        turn.next_recognition += 1;
        turn.final_result = result.final_result;
        Ok(())
    }

    /// Submit only the current final result through the real runtime facade.
    ///
    /// The caller must keep this session exclusively locked through the await;
    /// an interrupt invalidates the turn before any subsequent submission.
    pub async fn submit_final(
        &mut self,
        turn_id: u64,
        identity: VoiceRequestIdentity,
        facade: &Arc<RuntimeFacade>,
    ) -> Result<RunAccepted, VoiceError> {
        if self.playback.is_some() {
            return Err(VoiceError::PlaybackPending);
        }
        let turn = self.current.as_mut().ok_or(VoiceError::Turn)?;
        if turn.id != turn_id || !turn_is_current(&self.epoch, turn) {
            return Err(VoiceError::Turn);
        }
        if !turn.final_result || turn.submitted {
            return Err(VoiceError::Final);
        }
        let (text, expires_at, reservation) = turn.text.take().ok_or(VoiceError::Final)?;
        if Instant::now() >= expires_at {
            return Err(VoiceError::Time);
        }
        let request = CommandRequest {
            skill_invocations: None,
            thread_id: identity.thread_id,
            request_id: identity.request_id,
            user_message: text,
            snapshot_fingerprint: identity.snapshot_fingerprint,
            agent_id: identity.agent_id,
            input_parts: Vec::new(),
        };
        request
            .validate()
            .map_err(|error| VoiceError::Command(error.to_string()))?;
        turn.submitted = true;
        let result = facade
            .start_with_budget(request, turn.budget.clone())
            .await
            .map_err(|error| VoiceError::Runtime(error.to_string()));
        drop(reservation);
        if let Ok(accepted) = &result {
            turn.run_id = Some(accepted.run_id.clone());
        }
        if !turn_is_current(&self.epoch, turn) {
            if let Some(run_id) = &turn.run_id {
                facade
                    .cancel(run_id, "voice interruption during admission")
                    .await
                    .map_err(|error| VoiceError::Runtime(error.to_string()))?;
            }
            return Err(VoiceError::Interrupted);
        }
        let accepted = result?;
        self.playback = Some(Playback {
            turn_id,
            budget: turn.budget.clone(),
            next_frame: 0,
            total_duration: Duration::ZERO,
            queued_bytes: 0,
            frames: VecDeque::new(),
            stopping: false,
            synthesis_stopped: false,
            sending_stopped: false,
            buffer_cleared: false,
            playback_stopped: false,
        });
        Ok(accepted)
    }

    /// Queue a simulated synthesis chunk for the still-current turn.
    pub fn push_playback(&mut self, frame: VoiceFrame) -> Result<(), VoiceError> {
        let turn = self.current.as_ref().ok_or(VoiceError::Turn)?;
        if turn.id != frame.turn_id || !turn_is_current(&self.epoch, turn) {
            return Err(VoiceError::Turn);
        }
        if frame.captured_at < turn.began_at {
            return Err(VoiceError::Time);
        }
        let playback = self.playback.as_mut().ok_or(VoiceError::Turn)?;
        if playback.turn_id != frame.turn_id || playback.stopping {
            return Err(VoiceError::Turn);
        }
        let (next, total, bytes, buffered) = queue_frame(
            self.limits,
            &playback.budget,
            playback.next_frame,
            playback.total_duration,
            playback.queued_bytes,
            frame,
        )?;
        playback.next_frame = next;
        playback.total_duration = total;
        playback.queued_bytes = bytes;
        playback.frames.push_back(buffered);
        Ok(())
    }

    /// Transfer a synthesis chunk to the sender while retaining its reservation.
    pub fn pop_playback(&mut self, turn_id: u64) -> Result<Option<BufferedVoiceFrame>, VoiceError> {
        if self
            .current
            .as_ref()
            .is_none_or(|turn| turn.id != turn_id || !turn_is_current(&self.epoch, turn))
        {
            return Err(VoiceError::Turn);
        }
        let playback = self.playback.as_mut().ok_or(VoiceError::Turn)?;
        if playback.turn_id != turn_id || playback.stopping {
            return Err(VoiceError::Turn);
        }
        let frame = playback.frames.pop_front();
        if let Some(frame) = &frame {
            playback.queued_bytes -= frame.frame.bytes.len();
            validate_time(frame.frame.captured_at, frame.frame.expires_at)?;
        }
        Ok(frame)
    }

    /// Record natural completion only after the player and sender have drained.
    pub fn complete_playback(&mut self, turn_id: u64) -> Result<(), VoiceError> {
        if self
            .current
            .as_ref()
            .is_none_or(|turn| turn.id != turn_id || !turn_is_current(&self.epoch, turn))
        {
            return Err(VoiceError::Turn);
        }
        let playback = self.playback.as_ref().ok_or(VoiceError::Turn)?;
        if playback.turn_id != turn_id || playback.stopping || !playback.frames.is_empty() {
            return Err(VoiceError::Turn);
        }
        self.playback = None;
        Ok(())
    }

    /// Finish a turn only after the real run is terminal and acknowledged.
    pub async fn finish_turn(
        &mut self,
        turn_id: u64,
        facade: &Arc<RuntimeFacade>,
    ) -> Result<(), VoiceError> {
        let turn = self.current.as_ref().ok_or(VoiceError::Turn)?;
        if turn.id != turn_id || !turn_is_current(&self.epoch, turn) {
            return Err(VoiceError::Turn);
        }
        if self.playback.is_some() {
            return Err(VoiceError::PlaybackPending);
        }
        let epoch = turn.epoch;
        let run_id = turn.run_id.clone().ok_or(VoiceError::Final)?;
        let snapshot = facade
            .get_run_snapshot(&run_id)
            .await
            .map_err(|error| VoiceError::Runtime(error.to_string()))?;
        if !snapshot.state.is_terminal() || snapshot.ack_required {
            return Err(VoiceError::Final);
        }
        self.epoch
            .compare_exchange(epoch, epoch + 1, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| VoiceError::Interrupted)?;
        self.current = None;
        Ok(())
    }

    /// Invalidate the current turn. The caller must request run cancellation.
    pub fn interrupt(&mut self, turn_id: u64) -> Result<InterruptedVoice, VoiceError> {
        if self.current.as_ref().is_none_or(|turn| turn.id != turn_id) {
            return Err(VoiceError::Turn);
        }
        if let Ok(handle) = self.interrupt_handle(turn_id) {
            handle.cancel(turn_id);
        }
        let turn = self.current.take().ok_or(VoiceError::Turn)?;
        let playback_stop_required = if let Some(playback) = self.playback.as_mut() {
            if playback.turn_id == turn_id {
                playback.stopping = true;
                playback.frames.clear();
                playback.queued_bytes = 0;
                true
            } else {
                false
            }
        } else {
            false
        };
        Ok(InterruptedVoice {
            run_id: turn.run_id,
            playback_stop_required,
        })
    }

    /// Record a real adapter confirmation; return true only after all four.
    pub fn confirm_stop(
        &mut self,
        turn_id: u64,
        confirmation: StopConfirmation,
    ) -> Result<bool, VoiceError> {
        let playback = self.playback.as_mut().ok_or(VoiceError::Stop)?;
        if playback.turn_id != turn_id || !playback.stopping {
            return Err(VoiceError::Stop);
        }
        match confirmation {
            StopConfirmation::Synthesis => playback.synthesis_stopped = true,
            StopConfirmation::Sending => playback.sending_stopped = true,
            StopConfirmation::Buffer => playback.buffer_cleared = true,
            StopConfirmation::Playback => playback.playback_stopped = true,
        }
        let complete = playback.synthesis_stopped
            && playback.sending_stopped
            && playback.buffer_cleared
            && playback.playback_stopped;
        if complete {
            self.playback = None;
        }
        Ok(complete)
    }
}

fn turn_is_current(epoch: &AtomicU64, turn: &Turn) -> bool {
    epoch.load(Ordering::Acquire) == turn.epoch && !turn.budget.is_cancelled()
}

fn validate_time(captured_at: Instant, expires_at: Instant) -> Result<(), VoiceError> {
    let now = Instant::now();
    if captured_at > now
        || expires_at <= now
        || expires_at
            .checked_duration_since(captured_at)
            .is_none_or(|lifetime| lifetime.is_zero() || lifetime > Duration::from_secs(35))
    {
        return Err(VoiceError::Time);
    }
    Ok(())
}

fn queue_frame(
    limits: VoiceLimits,
    budget: &TaskBudget,
    expected: u64,
    total_duration: Duration,
    queued_bytes: usize,
    frame: VoiceFrame,
) -> Result<(u64, Duration, usize, BufferedVoiceFrame), VoiceError> {
    if frame.sequence != expected || expected >= limits.frames as u64 {
        return Err(VoiceError::Sequence);
    }
    validate_time(frame.captured_at, frame.expires_at)?;
    let total = total_duration
        .checked_add(frame.duration)
        .filter(|total| *total <= limits.audio_duration)
        .ok_or(VoiceError::Capacity)?;
    let bytes = queued_bytes
        .checked_add(frame.bytes.len())
        .filter(|bytes| *bytes <= limits.buffered_bytes)
        .ok_or(VoiceError::Capacity)?;
    if frame.duration.is_zero() || frame.bytes.is_empty() || frame.bytes.len() > limits.frame_bytes
    {
        return Err(VoiceError::Capacity);
    }
    budget
        .check_item_bytes(frame.bytes.len())
        .map_err(|error| VoiceError::Budget(error.to_string()))?;
    let reservation = budget
        .reserve_bytes(frame.bytes.len())
        .map_err(|error| VoiceError::Budget(error.to_string()))?;
    Ok((
        expected + 1,
        total,
        bytes,
        BufferedVoiceFrame {
            frame,
            _reservation: reservation,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::budget::ResourceLimits;

    fn budget() -> TaskBudget {
        TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap()
    }

    fn frame(turn_id: u64, sequence: u64, size: usize) -> VoiceFrame {
        let now = Instant::now();
        VoiceFrame {
            turn_id,
            sequence,
            captured_at: now,
            expires_at: now + Duration::from_secs(1),
            duration: Duration::from_millis(20),
            bytes: vec![1; size],
        }
    }

    fn recognition(turn_id: u64, sequence: u64, final_result: bool) -> Recognition {
        let now = Instant::now();
        Recognition {
            turn_id,
            sequence,
            captured_at: now,
            expires_at: now + Duration::from_secs(1),
            text: "hello".to_string(),
            final_result,
        }
    }

    #[test]
    fn audio_is_ordered_bounded_and_held_until_consumed() {
        let mut voice = VoiceSession::new(VoiceLimits::default()).unwrap();
        let shared = budget();
        voice.begin_turn(1, shared.clone()).unwrap();
        assert!(matches!(
            voice.push_frame(frame(1, 1, 8)),
            Err(VoiceError::Sequence)
        ));
        voice.push_frame(frame(1, 0, 8)).unwrap();
        assert!(matches!(
            voice.push_frame(frame(1, 0, 8)),
            Err(VoiceError::Sequence)
        ));
        let held = voice.pop_frame(1).unwrap().unwrap();
        assert_eq!(shared.snapshot().retained_bytes, 8);
        drop(held);
        assert_eq!(shared.snapshot().retained_bytes, 0);
        assert!(matches!(
            voice.push_frame(frame(1, 1, 256 * 1024 + 1)),
            Err(VoiceError::Capacity)
        ));
        let mut expired = frame(1, 1, 8);
        expired.captured_at = Instant::now() - Duration::from_secs(2);
        expired.expires_at = Instant::now() - Duration::from_secs(1);
        assert!(matches!(voice.push_frame(expired), Err(VoiceError::Time)));
    }

    #[test]
    fn draining_does_not_reset_frame_count_or_audio_duration() {
        let limits = VoiceLimits {
            frame_bytes: 8,
            buffered_bytes: 8,
            frames: 2,
            audio_duration: Duration::from_millis(20),
            text_bytes: 8,
            recognition_updates: 2,
        };
        let mut voice = VoiceSession::new(limits).unwrap();
        voice.begin_turn(1, budget()).unwrap();
        voice.push_frame(frame(1, 0, 8)).unwrap();
        drop(voice.pop_frame(1).unwrap().unwrap());
        assert!(matches!(
            voice.push_frame(frame(1, 1, 8)),
            Err(VoiceError::Capacity)
        ));

        let mut future = frame(1, 1, 8);
        future.captured_at = Instant::now() + Duration::from_secs(1);
        future.expires_at = future.captured_at + Duration::from_secs(1);
        assert!(matches!(voice.push_frame(future), Err(VoiceError::Time)));
    }

    #[test]
    fn only_one_current_final_is_available_and_old_turns_stay_invalid() {
        let mut voice = VoiceSession::new(VoiceLimits::default()).unwrap();
        voice.begin_turn(7, budget()).unwrap();
        voice.push_frame(frame(7, 0, 8)).unwrap();
        voice.recognize(recognition(7, 0, false)).unwrap();
        assert!(!voice.current.as_ref().unwrap().final_result);
        assert!(matches!(
            voice.recognize(recognition(7, 0, true)),
            Err(VoiceError::Sequence)
        ));
        voice.recognize(recognition(7, 1, true)).unwrap();
        assert!(matches!(
            voice.recognize(recognition(7, 2, true)),
            Err(VoiceError::Turn)
        ));
        voice.interrupt(7).unwrap();
        voice.begin_turn(8, budget()).unwrap();
        assert!(matches!(
            voice.push_frame(frame(7, 1, 8)),
            Err(VoiceError::Turn)
        ));
        assert!(matches!(
            voice.recognize(recognition(7, 2, true)),
            Err(VoiceError::Turn)
        ));
    }

    #[test]
    fn interrupt_handle_cancels_shared_budget_without_session_access() {
        let mut voice = VoiceSession::new(VoiceLimits::default()).unwrap();
        let old_budget = budget();
        voice.begin_turn(7, old_budget.clone()).unwrap();
        voice.push_frame(frame(7, 0, 8)).unwrap();
        let held = voice.pop_frame(7).unwrap().unwrap();
        let handle = voice.interrupt_handle(7).unwrap();
        assert!(!handle.cancel(8));
        let outside = handle.clone();
        assert!(
            std::thread::spawn(move || outside.cancel(7))
                .join()
                .unwrap()
        );
        assert!(old_budget.is_cancelled());
        assert!(matches!(
            voice.push_frame(frame(7, 0, 8)),
            Err(VoiceError::Turn)
        ));
        voice.interrupt(7).unwrap();
        assert_eq!(old_budget.snapshot().retained_bytes, 8);
        drop(held);
        assert_eq!(old_budget.snapshot().retained_bytes, 0);
        let new_budget = budget();
        voice.begin_turn(8, new_budget.clone()).unwrap();
        assert!(!handle.cancel(7));
        assert!(!new_budget.is_cancelled());
    }

    #[test]
    fn playback_requires_independent_stop_confirmations() {
        let mut voice = VoiceSession::new(VoiceLimits::default()).unwrap();
        let shared = budget();
        voice.begin_turn(1, shared.clone()).unwrap();
        voice.playback = Some(Playback {
            turn_id: 1,
            budget: shared,
            next_frame: 0,
            total_duration: Duration::ZERO,
            queued_bytes: 0,
            frames: VecDeque::new(),
            stopping: false,
            synthesis_stopped: false,
            sending_stopped: false,
            buffer_cleared: false,
            playback_stopped: false,
        });
        voice.push_playback(frame(1, 0, 8)).unwrap();
        assert!(voice.interrupt(1).unwrap().playback_stop_required);
        assert!(matches!(
            voice.push_playback(frame(1, 1, 8)),
            Err(VoiceError::Turn)
        ));
        for part in [
            StopConfirmation::Synthesis,
            StopConfirmation::Sending,
            StopConfirmation::Buffer,
        ] {
            assert!(!voice.confirm_stop(1, part).unwrap());
        }
        assert!(voice.confirm_stop(1, StopConfirmation::Playback).unwrap());
        assert!(matches!(
            voice.confirm_stop(1, StopConfirmation::Playback),
            Err(VoiceError::Stop)
        ));
    }
}
