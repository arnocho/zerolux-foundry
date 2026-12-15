use std::time::Duration;

use crate::failure::{NodeFailure, RetryClass};

/// Retries an agent node gets when it declares no `retry:` (`DEFAULT_NODE_MAX_RETRIES`).
pub const DEFAULT_NODE_MAX_RETRIES: u32 = 2;
/// The base delay when a node declares none (`DEFAULT_NODE_RETRY_DELAY_MS`).
pub const DEFAULT_NODE_RETRY_DELAY: Duration = Duration::from_millis(3000);
/// The retry budget once a rate limit was seen.
const RATE_LIMIT_MAX_RETRIES: u32 = 5;
/// The retry budget of an overload.
const OVERLOAD_MAX_RETRIES: u32 = 5;

/// Which failures a node's `retry.on_error` selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnError {
    /// Transient, rate-limit and overload failures (the default).
    Transient,
    /// Those, and a final output that did not meet its schema.
    SchemaUnmet,
    /// Those, and failures of unknown cause.
    All,
}

impl OnError {
    /// Read the `on_error` value of a workflow file.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "transient" => Some(Self::Transient),
            "schema_unmet" => Some(Self::SchemaUnmet),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// A node's `retry:` block as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryConfig {
    /// `max_attempts`: how many times the node may be retried.
    pub max_attempts: u32,
    /// `delay_ms`: the base delay; 3000 when absent.
    pub delay_ms: Option<u64>,
    /// `on_error`: which failures are retried; `transient` when absent.
    pub on_error: Option<OnError>,
}

/// The retry policy a node runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// How many retries the node declares.
    pub max_retries: u32,
    /// The base delay.
    pub delay: Duration,
    /// Which failures are retried.
    pub on_error: OnError,
}

impl RetryPolicy {
    /// The policy of an agent node: its `retry:` block, or two retries on transient
    /// failures when it has none (`getEffectiveNodeRetryConfig`).
    pub fn for_agent(config: Option<&RetryConfig>) -> Self {
        match config {
            Some(config) => Self::from_config(config),
            None => Self {
                max_retries: DEFAULT_NODE_MAX_RETRIES,
                delay: DEFAULT_NODE_RETRY_DELAY,
                on_error: OnError::Transient,
            },
        }
    }

    /// The policy of a script or bash node: only what it declares. Without a `retry:`
    /// block it runs once (`getExplicitNodeRetryConfig`).
    pub fn for_exec(config: Option<&RetryConfig>) -> Option<Self> {
        config.map(Self::from_config)
    }

    fn from_config(config: &RetryConfig) -> Self {
        Self {
            max_retries: config.max_attempts,
            delay: config
                .delay_ms
                .map_or(DEFAULT_NODE_RETRY_DELAY, Duration::from_millis),
            on_error: config.on_error.unwrap_or(OnError::Transient),
        }
    }
}

/// True when `on_error` selects a failure of this class (`onErrorSelects`).
pub fn on_error_selects(class: RetryClass, on_error: OnError) -> bool {
    match class {
        RetryClass::Fatal => false,
        RetryClass::Transient | RetryClass::RateLimited | RetryClass::Overloaded => true,
        RetryClass::SchemaUnmet => on_error != OnError::Transient,
        RetryClass::Unknown => on_error == OnError::All,
    }
}

/// The delays of the patient classes. The reference's values, shortened by tests.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetryTiming {
    /// The flat delay after a rate limit (45 s), before jitter.
    pub rate_limit_delay: Duration,
    /// The first delay after an overload (45 s), doubled each attempt, before jitter.
    pub overload_delay: Duration,
    /// The most an overload delay grows to (300 s), before jitter.
    pub overload_max_delay: Duration,
    /// Spread the patient delays over 0.5x to 1.5x, so parallel nodes do not retry together.
    pub jitter: bool,
}

impl Default for RetryTiming {
    fn default() -> Self {
        Self {
            rate_limit_delay: Duration::from_secs(45),
            overload_delay: Duration::from_secs(45),
            overload_max_delay: Duration::from_secs(300),
            jitter: true,
        }
    }
}

impl RetryTiming {
    /// Delays of a few milliseconds, for tests.
    pub fn immediate() -> Self {
        Self {
            rate_limit_delay: Duration::from_millis(2),
            overload_delay: Duration::from_millis(2),
            overload_max_delay: Duration::from_millis(8),
            jitter: false,
        }
    }

    fn spread(&self, delay: Duration) -> Duration {
        if !self.jitter {
            return delay;
        }
        // A uniform draw in [0, 1) from a random UUID: no generator is otherwise needed.
        let bytes = uuid::Uuid::new_v4().into_bytes();
        let draw = u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]) as f64
            / (u64::MAX as f64 + 1.0);
        delay.mul_f64(0.5 + draw)
    }

    /// The wait before retry number `attempt` (from 0) of a failure of this class
    /// (`getRetryDelayMs`).
    pub fn delay(&self, class: RetryClass, attempt: u32, base: Duration) -> Duration {
        let doubling = 2_u32.saturating_pow(attempt.min(16));
        match class {
            RetryClass::RateLimited => self.spread(self.rate_limit_delay),
            RetryClass::Overloaded => self.spread(
                self.overload_delay
                    .saturating_mul(doubling)
                    .min(self.overload_max_delay),
            ),
            _ => base.saturating_mul(doubling),
        }
    }
}

/// A retry that was decided: the content of the original `node_retry_scheduled` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryScheduled {
    /// The class of the failure being retried.
    pub retry_class: RetryClass,
    /// Which retry this is, from 1.
    pub retry_attempt: u32,
    /// The retry budget in force.
    pub max_retries: u32,
    /// How long the node waits first.
    pub delay: Duration,
}

/// The retry bookkeeping of one node execution.
#[derive(Debug, Clone, Copy, Default)]
pub struct RetryState {
    attempt: u32,
    saw_rate_limit: bool,
}

impl RetryState {
    /// Decide whether `failure` is retried under `policy`, and after how long
    /// (`runNodeRetryLoop`).
    pub fn next(
        &mut self,
        policy: &RetryPolicy,
        timing: &RetryTiming,
        failure: &NodeFailure,
    ) -> Option<RetryScheduled> {
        if !failure.retryable {
            return None;
        }
        let class = failure.kind.retry_class();
        if !on_error_selects(class, policy.on_error) {
            return None;
        }
        if class == RetryClass::RateLimited {
            self.saw_rate_limit = true;
        }
        let max_retries = policy
            .max_retries
            .max(if self.saw_rate_limit {
                RATE_LIMIT_MAX_RETRIES
            } else {
                0
            })
            .max(if class == RetryClass::Overloaded {
                OVERLOAD_MAX_RETRIES
            } else {
                0
            });
        if self.attempt >= max_retries {
            return None;
        }
        let delay = timing.delay(class, self.attempt, policy.delay);
        self.attempt += 1;
        Some(RetryScheduled {
            retry_class: class,
            retry_attempt: self.attempt,
            max_retries,
            delay,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::failure::{FailureClass, NodeFailureKind};

    fn failure(kind: NodeFailureKind) -> NodeFailure {
        NodeFailure::new(kind, "it failed")
    }

    fn schema_policy() -> RetryPolicy {
        RetryPolicy::for_agent(Some(&RetryConfig {
            max_attempts: 2,
            delay_ms: Some(10),
            on_error: Some(OnError::SchemaUnmet),
        }))
    }

    #[test]
    fn max_attempts_counts_retries() {
        let mut state = RetryState::default();
        let timing = RetryTiming::immediate();
        let miss = failure(NodeFailureKind::Provider(FailureClass::SchemaUnmet));
        let first = state.next(&schema_policy(), &timing, &miss);
        assert_eq!(
            first.map(|retry| (retry.retry_attempt, retry.max_retries, retry.delay)),
            Some((1, 2, Duration::from_millis(10)))
        );
        let second = state.next(&schema_policy(), &timing, &miss);
        assert_eq!(
            second.map(|retry| (retry.retry_attempt, retry.delay)),
            Some((2, Duration::from_millis(20)))
        );
        assert_eq!(
            state.next(&schema_policy(), &timing, &miss),
            None,
            "three attempts in all"
        );
    }

    #[test]
    fn on_error_selects_classes_as_the_reference_does() {
        let default_policy = RetryPolicy::for_agent(None);
        let timing = RetryTiming::immediate();
        let retried = |policy: &RetryPolicy, kind: NodeFailureKind| {
            RetryState::default()
                .next(policy, &timing, &failure(kind))
                .is_some()
        };
        assert!(retried(
            &default_policy,
            NodeFailureKind::Provider(FailureClass::Transient)
        ));
        assert!(retried(&default_policy, NodeFailureKind::Timeout));
        assert!(!retried(
            &default_policy,
            NodeFailureKind::Provider(FailureClass::SchemaUnmet)
        ));
        assert!(!retried(
            &default_policy,
            NodeFailureKind::Provider(FailureClass::Unknown)
        ));
        assert!(!retried(
            &default_policy,
            NodeFailureKind::Provider(FailureClass::QuotaExhausted)
        ));
        assert!(!retried(&default_policy, NodeFailureKind::Config));
        assert!(retried(
            &schema_policy(),
            NodeFailureKind::Provider(FailureClass::SchemaUnmet)
        ));
        assert!(!retried(&schema_policy(), NodeFailureKind::ExecFailed));
        let all = RetryPolicy {
            on_error: OnError::All,
            ..default_policy
        };
        assert!(retried(&all, NodeFailureKind::ExecFailed));
        assert!(!retried(&all, NodeFailureKind::Cancelled));
        let mut contract = failure(NodeFailureKind::OutputContract);
        contract.retryable = false;
        assert_eq!(RetryState::default().next(&all, &timing, &contract), None);
    }

    #[test]
    fn rate_limits_and_overloads_get_the_wider_budget() {
        let policy = RetryPolicy {
            max_retries: 1,
            delay: Duration::from_millis(1),
            on_error: OnError::Transient,
        };
        let timing = RetryTiming::immediate();
        let mut state = RetryState::default();
        let limited = failure(NodeFailureKind::Provider(FailureClass::RateLimited));
        let retries = std::iter::from_fn(|| state.next(&policy, &timing, &limited)).count();
        assert_eq!(retries, 5);
        let mut state = RetryState::default();
        let overloaded = failure(NodeFailureKind::Provider(FailureClass::Overloaded));
        let delays: Vec<Duration> =
            std::iter::from_fn(|| state.next(&policy, &timing, &overloaded))
                .map(|retry| retry.delay)
                .collect();
        assert_eq!(delays, [2, 4, 8, 8, 8].map(Duration::from_millis));
        // A transient failure after a rate limit keeps the wider budget.
        let mut state = RetryState::default();
        assert!(state.next(&policy, &timing, &limited).is_some());
        let transient = failure(NodeFailureKind::Provider(FailureClass::Transient));
        assert_eq!(
            state
                .next(&policy, &timing, &transient)
                .map(|retry| retry.max_retries),
            Some(5)
        );
    }

    #[test]
    fn jitter_stays_within_half_and_one_and_a_half() {
        let timing = RetryTiming::default();
        for _ in 0..50 {
            let delay = timing.delay(RetryClass::RateLimited, 0, Duration::ZERO);
            assert!(
                delay >= Duration::from_millis(22_500) && delay < Duration::from_millis(67_500),
                "{delay:?}"
            );
        }
        assert_eq!(
            timing.delay(RetryClass::Transient, 3, Duration::from_millis(3000)),
            Duration::from_secs(24)
        );
        assert_eq!(RetryPolicy::for_exec(None), None);
        assert_eq!(OnError::parse("schema_unmet"), Some(OnError::SchemaUnmet));
    }
}
