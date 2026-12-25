//! Read Cargo's artifact paths without assuming a shared deps directory.

pub(crate) fn cargo_artifacts(
    messages: &str,
) -> impl DoubleEndedIterator<Item = serde_json::Result<serde_json::Value>> + '_ {
    messages
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .filter(|message| match message {
            Ok(message) => message["reason"] == "compiler-artifact",
            Err(_) => true,
        })
}
