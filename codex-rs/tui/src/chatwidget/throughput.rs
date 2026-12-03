//! Connects live turn notifications to the throughput display.

use std::time::Duration;
use std::time::Instant;

use super::ChatWidget;
use crate::throughput::TurnThroughput;
use crate::throughput::format_tps;

impl ChatWidget {
    pub(super) fn start_turn_throughput(&mut self, turn_id: &str, now: Instant) {
        let model = self.current_model().to_owned();
        let baseline = self
            .token_info
            .as_ref()
            .and_then(|info| u64::try_from(info.total_token_usage.output_tokens).ok())
            .or_else(|| (!self.turn_lifecycle.has_turn_history).then_some(0));
        self.throughput.start_turn(turn_id, &model, baseline, now);
    }

    pub(super) fn tick_throughput(&mut self, now: Instant) {
        if self
            .throughput
            .next_expiration()
            .is_some_and(|expires_at| now >= expires_at)
        {
            self.throughput.prune(now);
            self.refresh_status_line();
        }
        if let Some(expires_at) = self.throughput.next_expiration() {
            self.frame_requester
                .schedule_frame_in(expires_at.saturating_duration_since(now));
        }
        // The working row can be replaced by the streaming transcript.
        if self.bottom_pane.status_widget().is_none() && self.live_turn_throughput().is_some() {
            self.frame_requester
                .schedule_frame_in(Duration::from_secs(1));
        }
    }

    pub(super) fn live_turn_throughput(&self) -> Option<&TurnThroughput> {
        self.throughput
            .active_turn()
            .filter(|_| self.turn_lifecycle.agent_turn_running && !self.statusline_disconnected)
    }

    pub(super) fn model_throughput_label(&self) -> Option<String> {
        self.throughput
            .average_tokens_per_second(self.current_model(), Instant::now())
            .map(format_tps)
    }
}
