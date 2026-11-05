//! Small async helpers, so the crate needs no `futures` dependency.

use std::future::Future;
use std::pin::Pin;
use std::task::Poll;

/// Runs `futures` concurrently on the current task and returns their outputs in order.
pub(crate) async fn join_all<F: Future>(futures: impl IntoIterator<Item = F>) -> Vec<F::Output> {
    let mut pending: Vec<Pin<Box<F>>> = futures.into_iter().map(Box::pin).collect();
    let mut outputs: Vec<Option<F::Output>> = pending.iter().map(|_| None).collect();
    std::future::poll_fn(move |cx| {
        let mut all_done = true;
        for (future, output) in pending.iter_mut().zip(outputs.iter_mut()) {
            if output.is_none() {
                match future.as_mut().poll(cx) {
                    Poll::Ready(value) => *output = Some(value),
                    Poll::Pending => all_done = false,
                }
            }
        }
        if all_done {
            Poll::Ready(outputs.drain(..).flatten().collect())
        } else {
            Poll::Pending
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::join_all;

    #[tokio::test]
    async fn outputs_come_back_in_input_order() {
        let outputs = join_all((0..5).map(|i| async move {
            // Later futures finish first.
            for _ in 0..(5 - i) {
                tokio::task::yield_now().await;
            }
            i
        }))
        .await;
        assert_eq!(outputs, vec![0, 1, 2, 3, 4]);
    }
}
