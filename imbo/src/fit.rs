//! Checking a job's schema and result, in a process of their own (`imbo
//! fit`): a schema of a few lines can make the check take all the time and
//! memory there is, and only from outside can it be stopped.

use std::io::{Read, Write};
use std::process::Stdio;
use std::time::Duration;

use imbo_proto::fit;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;

const TIME: Duration = Duration::from_secs(5);
const MEMORY: u64 = 512 << 20;

#[derive(Serialize, Deserialize)]
struct Ask {
    schema: Value,
    result: Option<Value>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Said {
    Fits,
    /// The result is a string, and the JSON in it fits.
    FitsRead,
    Wrong(Vec<String>),
    /// The schema can't be used.
    Unusable(String),
}

/// `Err` says why the schema can't be used.
pub async fn schema(schema: &Value) -> Result<(), String> {
    match ask(schema, None).await {
        Said::Unusable(why) => Err(why),
        _ => Ok(()),
    }
}

/// The result as it is, or as the JSON a string holds, whichever fits;
/// otherwise what is wrong with it. The outer `Err` is as in [`schema`].
pub async fn result(schema: &Value, result: Value) -> Result<Result<Value, Vec<String>>, String> {
    Ok(match ask(schema, Some(&result)).await {
        Said::Fits => Ok(result),
        Said::FitsRead => Ok(read(&result).unwrap_or(result)),
        Said::Wrong(wrong) => Err(wrong),
        Said::Unusable(why) => return Err(why),
    })
}

fn read(result: &Value) -> Option<Value> {
    serde_json::from_str(result.as_str()?).ok()
}

fn check(a: &Ask) -> Said {
    let schema = match fit::schema(&a.schema) {
        Ok(s) => s,
        Err(why) => return Said::Unusable(why),
    };
    let Some(result) = &a.result else {
        return Said::Fits;
    };
    let wrong = fit::misfits(&schema, result);
    if wrong.is_empty() {
        return Said::Fits;
    }
    match read(result) {
        Some(v) if fit::misfits(&schema, &v).is_empty() => Said::FitsRead,
        _ => Said::Wrong(wrong),
    }
}

/// `imbo fit`: one question on stdin, the answer on stdout.
pub fn child() -> i32 {
    let mut text = vec![];
    let asked = std::io::stdin().read_to_end(&mut text);
    let Some(ask) = asked.ok().and_then(|_| serde_json::from_slice(&text).ok()) else {
        return 2;
    };
    let said = serde_json::to_vec(&check(&ask)).unwrap_or_default();
    i32::from(std::io::stdout().write_all(&said).is_err())
}

async fn ask(schema: &Value, result: Option<&Value>) -> Said {
    let couldnt = |e: String| Said::Unusable(format!("Imbo couldn't check it: {e}"));
    let text = serde_json::json!({ "schema": schema, "result": result }).to_string();
    let child = tokio::process::Command::new(crate::paths::exe())
        .arg("fit")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return couldnt(e.to_string()),
    };
    let pid = child.id().unwrap_or_default();
    let stdin = child.stdin.take();
    let answer = async {
        if let Some(mut stdin) = stdin {
            stdin.write_all(text.as_bytes()).await?;
        }
        child.wait_with_output().await
    };
    let too_big = async {
        while crate::procs::memory(pid).is_none_or(|m| m < MEMORY) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let out = tokio::select! {
        out = answer => out,
        () = too_big => return Said::Unusable("It takes too much memory to check.".into()),
        () = tokio::time::sleep(TIME) => return Said::Unusable("It takes too long to check.".into()),
    };
    match out.map(|o| serde_json::from_slice(&o.stdout)) {
        Ok(Ok(said)) => said,
        Ok(Err(e)) => couldnt(e.to_string()),
        Err(e) => couldnt(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_result_written_as_a_string_is_read() {
        let said = |result: Value| {
            check(&Ask {
                schema: json!({ "type": "object", "required": ["n"] }),
                result: Some(result),
            })
        };
        assert_eq!(said(json!({ "n": 1 })), Said::Fits);
        assert_eq!(said(json!("{\"n\": 1}")), Said::FitsRead);
        assert!(matches!(said(json!("{\"m\": 1}")), Said::Wrong(w) if w[0].contains("object")));
        assert!(matches!(said(json!(null)), Said::Wrong(_)));
    }
}
