//! End-to-end output throughput for the TUI.
//!
//! A turn's wall-clock duration includes first-token latency, tool calls, and
//! gaps between model requests. During a live turn, streamed text estimates
//! output until the server reports usage. The history uses reported tokens
//! and the full duration of successfully completed turns.

use std::collections::VecDeque;
use std::time::Duration;
use std::time::Instant;

const CHARS_PER_TOKEN: f64 = 4.0;
const LIVE_MIN_DURATION: Duration = Duration::from_secs(1);
const HISTORY_WINDOW: Duration = Duration::from_secs(30 * 60);

#[derive(Debug)]
pub(crate) struct TurnThroughput {
    id: String,
    model: String,
    started_at: Instant,
    last_total_output_tokens: Option<u64>,
    measured_output_tokens: u64,
    pending_chars: usize,
}

impl TurnThroughput {
    fn record_usage(&mut self, total: u64) -> bool {
        let Some(previous) = self.last_total_output_tokens else {
            return false;
        };
        if total < previous {
            // A reset breaks the cumulative baseline for the rest of the turn.
            self.last_total_output_tokens = None;
        }
        if total <= previous {
            return false;
        }
        self.last_total_output_tokens = Some(total);
        self.measured_output_tokens = self.measured_output_tokens.saturating_add(total - previous);
        self.pending_chars = 0;
        true
    }

    pub(crate) fn live_tokens_per_second(&self, now: Instant) -> Option<f64> {
        let elapsed = now.saturating_duration_since(self.started_at);
        let tokens =
            self.measured_output_tokens as f64 + self.pending_chars as f64 / CHARS_PER_TOKEN;
        (tokens > 0.0 && elapsed >= LIVE_MIN_DURATION).then(|| tokens / elapsed.as_secs_f64())
    }
}

#[derive(Clone, Debug)]
struct ThroughputSample {
    model: String,
    output_tokens: u64,
    duration: Duration,
    recorded_at: Instant,
}

#[derive(Debug, Default)]
pub(crate) struct ModelThroughputHistory {
    active_turn: Option<TurnThroughput>,
    samples: VecDeque<ThroughputSample>,
}

impl ModelThroughputHistory {
    pub(crate) fn start_turn(
        &mut self,
        id: &str,
        model: &str,
        total_output_tokens: Option<u64>,
        now: Instant,
    ) {
        if self.active_turn.as_ref().is_some_and(|turn| turn.id == id) {
            return;
        }
        self.active_turn = Some(TurnThroughput {
            id: id.to_owned(),
            model: model.to_owned(),
            started_at: now,
            last_total_output_tokens: total_output_tokens,
            measured_output_tokens: 0,
            pending_chars: 0,
        });
    }

    pub(crate) fn active_turn(&self) -> Option<&TurnThroughput> {
        self.active_turn.as_ref()
    }

    pub(crate) fn discard_turn(&mut self) {
        self.active_turn = None;
    }

    pub(crate) fn clone_history(&self) -> Self {
        Self {
            active_turn: None,
            samples: self.samples.clone(),
        }
    }

    pub(crate) fn record_stream_delta(&mut self, id: &str, delta: &str) {
        if let Some(turn) = self.active_turn.as_mut().filter(|turn| turn.id == id) {
            turn.pending_chars = turn.pending_chars.saturating_add(delta.chars().count());
        }
    }

    pub(crate) fn record_usage(&mut self, id: &str, total: u64) -> bool {
        self.active_turn
            .as_mut()
            .is_some_and(|turn| turn.id == id && turn.record_usage(total))
    }

    pub(crate) fn finish_turn(
        &mut self,
        id: &str,
        completed: bool,
        duration_ms: Option<i64>,
        now: Instant,
    ) {
        let Some(turn) = self.active_turn.take_if(|turn| turn.id == id) else {
            return;
        };
        if !completed
            || turn.last_total_output_tokens.is_none()
            || turn.measured_output_tokens == 0
            || turn.pending_chars > 0
        {
            return;
        }
        let duration = duration_ms
            .and_then(|millis| u64::try_from(millis).ok())
            .filter(|millis| *millis > 0)
            .map_or_else(
                || now.saturating_duration_since(turn.started_at),
                Duration::from_millis,
            );
        if duration.is_zero() {
            return;
        }

        self.prune(now);
        self.samples.push_back(ThroughputSample {
            model: turn.model,
            output_tokens: turn.measured_output_tokens,
            duration,
            recorded_at: now,
        });
    }

    pub(crate) fn average_tokens_per_second(&self, model: &str, now: Instant) -> Option<f64> {
        let mut total_tokens = 0u64;
        let mut total_duration = Duration::ZERO;
        for sample in self.samples.iter().filter(|sample| {
            sample.model == model
                && now.saturating_duration_since(sample.recorded_at) < HISTORY_WINDOW
        }) {
            total_tokens = total_tokens.saturating_add(sample.output_tokens);
            total_duration = total_duration.saturating_add(sample.duration);
        }
        (!total_duration.is_zero()).then(|| total_tokens as f64 / total_duration.as_secs_f64())
    }

    pub(crate) fn next_expiration(&self) -> Option<Instant> {
        self.samples
            .front()
            .map(|sample| sample.recorded_at + HISTORY_WINDOW)
    }

    pub(crate) fn prune(&mut self, now: Instant) {
        while self
            .next_expiration()
            .is_some_and(|expires_at| now >= expires_at)
        {
            self.samples.pop_front();
        }
    }
}

pub(crate) fn format_tps(tps: f64) -> String {
    if tps < 0.05 {
        "<0.1 tps".to_owned()
    } else if tps < 10.0 {
        format!("~{tps:.1} tps")
    } else {
        format!("~{tps:.0} tps")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_rate_includes_initial_wait_and_later_stalls() {
        let mut history = ModelThroughputHistory::default();
        let start = Instant::now();
        history.start_turn("turn", "model", Some(0), start);
        assert_eq!(
            history
                .active_turn()
                .unwrap()
                .live_tokens_per_second(start + Duration::from_secs(8)),
            None
        );
        history.record_stream_delta("turn", &"x".repeat(160));

        let turn = history.active_turn().unwrap();
        assert_eq!(
            turn.live_tokens_per_second(start + Duration::from_secs(8)),
            Some(5.0)
        );
        assert_eq!(
            turn.live_tokens_per_second(start + Duration::from_secs(40)),
            Some(1.0)
        );
    }

    #[test]
    fn live_rate_reconciles_usage_without_counting_duplicates_or_other_turns() {
        let mut history = ModelThroughputHistory::default();
        let start = Instant::now();
        history.start_turn("turn", "model", Some(100), start);
        history.record_stream_delta("turn", &"x".repeat(160));
        history.record_usage("turn", 180);
        history.record_stream_delta("turn", &"x".repeat(80));
        history.record_usage("turn", 180);
        history.record_usage("other-turn", 300);
        history.record_stream_delta("other-turn", &"x".repeat(400));

        assert_eq!(
            history
                .active_turn()
                .unwrap()
                .live_tokens_per_second(start + Duration::from_secs(10)),
            Some(10.0)
        );
    }

    #[test]
    fn history_uses_total_tokens_over_full_turn_durations() {
        let mut history = ModelThroughputHistory::default();
        let start = Instant::now();
        history.start_turn("first", "model", Some(100), start);
        history.record_usage("first", 120);
        history.record_usage("first", 140);
        history.finish_turn("first", true, Some(8_000), start + Duration::from_secs(10));

        let second = start + Duration::from_secs(30);
        history.start_turn("second", "model", Some(140), second);
        history.record_usage("second", 160);
        history.finish_turn("second", true, None, second + Duration::from_secs(2));

        let third = start + Duration::from_secs(40);
        history.start_turn("third", "other-model", Some(160), third);
        history.record_usage("third", 300);
        history.finish_turn("third", true, Some(1_000), third + Duration::from_secs(1));

        assert_eq!(history.average_tokens_per_second("model", third), Some(6.0));
        let expires_at = third + HISTORY_WINDOW;
        history.prune(expires_at);
        assert_eq!(history.average_tokens_per_second("model", expires_at), None);
    }

    #[test]
    fn history_skips_incomplete_measurements() {
        let mut history = ModelThroughputHistory::default();
        let start = Instant::now();
        let end = start + Duration::from_secs(10);
        history.start_turn("interrupted", "model", Some(0), start);
        history.record_usage("interrupted", 40);
        history.finish_turn("interrupted", false, None, end);
        history.start_turn("missing-baseline", "model", None, start);
        history.record_usage("missing-baseline", 80);
        history.record_usage("missing-baseline", 120);
        history.finish_turn("missing-baseline", true, None, end);
        history.start_turn("reset", "model", Some(100), start);
        history.record_usage("reset", 20);
        history.record_usage("reset", 180);
        history.finish_turn("reset", true, None, end);
        history.start_turn("missing-usage", "model", Some(180), start);
        history.record_usage("missing-usage", 200);
        history.record_stream_delta("missing-usage", "unreported output");
        history.finish_turn("missing-usage", true, None, end);

        assert_eq!(history.average_tokens_per_second("model", end), None);
    }

    #[test]
    fn dropping_the_active_turn_preserves_completed_samples() {
        let mut history = ModelThroughputHistory::default();
        let start = Instant::now();
        history.start_turn("first", "model", Some(0), start);
        history.record_usage("first", 40);
        let end = start + Duration::from_secs(8);
        history.finish_turn("first", true, Some(8_000), end);

        history.start_turn("second", "model", Some(40), end);
        history.discard_turn();
        assert!(history.active_turn().is_none());
        assert_eq!(history.average_tokens_per_second("model", end), Some(5.0));
    }

    #[test]
    fn format_tps_keeps_slow_rates_visible() {
        assert_eq!(format_tps(45.4), "~45 tps");
        assert_eq!(format_tps(0.4), "~0.4 tps");
        assert_eq!(format_tps(0.02), "<0.1 tps");
    }
}
