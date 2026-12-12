//! Prepend text to a prepared task prompt in every carrier at once.
use crate::launch::LaunchSpec;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PrependError {
    Missing,
    Exposed,
    Transport,
}

/// The prompt reaches a leg as raw stdin or as a stream-json user event; that
/// carrier and `launch.prompt` change together. A prompt that also appears in
/// argv or env is refused, because changing only one copy would split them.
pub(crate) fn prepend(launch: &mut LaunchSpec, prefix: &str) -> Result<(), PrependError> {
    let old = launch.prompt.as_deref().ok_or(PrependError::Missing)?;
    rewrite(launch, format!("{prefix}{old}"))
}

/// Replace a prepared prompt in the same verified carrier.
pub(crate) fn rewrite(launch: &mut LaunchSpec, text: String) -> Result<(), PrependError> {
    let old = launch.prompt.as_deref().ok_or(PrependError::Missing)?;
    if !old.is_empty()
        && launch
            .argv
            .iter()
            .chain(launch.env.values())
            .any(|s| s == old || (old.len() >= 16 && s.contains(old)))
    {
        return Err(PrependError::Exposed);
    }
    if launch.stdin.as_deref() == Some(old) {
        launch.stdin = Some(text.clone());
    } else {
        let mut event: serde_json::Value =
            serde_json::from_str(launch.stdin.as_deref().unwrap_or(""))
                .map_err(|_| PrependError::Transport)?;
        if event["event"] != "user" || event["message"]["content"] != old {
            return Err(PrependError::Transport);
        }
        event["message"]["content"] = serde_json::json!(text);
        launch.stdin = Some(event.to_string() + "\n");
    }
    launch.prompt = Some(text);
    Ok(())
}
