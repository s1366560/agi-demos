use super::*;

/// Only race the remote computation. CompactionStart/End and the durable
/// surface replacement must always be allowed to finish their transactions.
pub(super) struct TurnSummarizer {
    pub(super) inner: PrefixReusingLlmSummarizer,
    pub(super) cancel: LoopCancellation,
}

const SUMMARY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[async_trait::async_trait]
impl CompactionSummarizerPort for TurnSummarizer {
    async fn summarize(
        &self,
        messages: &[agistack_core::DerivedModelMessage],
    ) -> CoreResult<String> {
        let raced = self
            .cancel
            .until_cancelled(tokio::time::timeout(
                SUMMARY_TIMEOUT,
                self.inner.summarize(messages),
            ))
            .await
            .ok_or_else(|| CoreError::Cancelled("summary cancelled".into()))?;
        match raced {
            Ok(res) => res,
            Err(_) => {
                tracing::warn!(
                    timeout_secs = SUMMARY_TIMEOUT.as_secs(),
                    "Stage-2 LLM compaction summarizer timed out; falling back to extractive summary"
                );
                agistack_core::ExtractiveCompactionSummarizer
                    .summarize(messages)
                    .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::{DerivedModelMessage, ModelStepOutput, SurfaceModelPort};

    struct CancelDuringSummary(LoopCancellation);

    #[async_trait::async_trait]
    impl SurfaceModelPort for CancelDuringSummary {
        async fn generate_step(
            &self,
            _: &EpochHeader,
            _: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.0.cancel();
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn cancel_interrupts_an_unresponsive_summary_model() {
        let cancel = LoopCancellation::new();
        let summarizer = TurnSummarizer {
            cancel: cancel.clone(),
            inner: PrefixReusingLlmSummarizer {
                model: Arc::new(CancelDuringSummary(cancel)),
                header: EpochHeader {
                    provider: "local".into(),
                    model: "test".into(),
                    reasoning_effort: None,
                    max_tokens: None,
                    tool_names: vec![],
                },
                tools: vec![],
            },
        };
        let result =
            tokio::time::timeout(std::time::Duration::from_secs(1), summarizer.summarize(&[]))
                .await
                .expect("cancellation must interrupt summarization");
        assert!(matches!(result, Err(CoreError::Cancelled(_))));
    }
}
