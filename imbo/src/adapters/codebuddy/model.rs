//! FLOW-MODEL for CodeBuddy Code, which runs the same plugins as Claude
//! Code: Imbo's in a window sees and changes what its session runs on
//! (`mods.ts`), and `codebuddy -p` lists what else there is.

use std::process::Command;

use imbo_proto::api::ModelOffer;
use serde::Deserialize;
use serde_json::Value;

use super::settings_file;
use crate::adapters::models::NoModel;
use crate::adapters::mods::{self, Choice, Ours};
use crate::adapters::{Install, on_path};

pub(super) const OURS: Ours = Ours {
    tool: imbo_proto::TOOL_CODEBUDDY,
    list: list_here,
    settings: settings_file,
    kept: &["model", "reasoningEffort"],
};

/// What `/effort` offers for a model that thinks and doesn't say how hard.
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// A model as CodeBuddy lists it. That it does so isn't in its public docs
/// (risk in DESIGN §28).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    supports_reasoning: bool,
    reasoning: Option<Reasoning>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reasoning {
    #[serde(default)]
    supported_efforts: Vec<String>,
}

pub(super) fn choices(listed: Value) -> Vec<Choice> {
    let listed: Vec<Value> = serde_json::from_value(listed).unwrap_or_default();
    let rows = listed
        .into_iter()
        .filter_map(|r| serde_json::from_value::<Row>(r).ok());
    rows.filter(|r| !r.disabled)
        .map(|r| {
            let said = r.reasoning.map(|r| r.supported_efforts).unwrap_or_default();
            let efforts = match said.is_empty() && r.supports_reasoning {
                true => EFFORTS.map(String::from).to_vec(),
                false => said,
            };
            Choice {
                offer: ModelOffer {
                    id: r.id.clone(),
                    name: r.name,
                    efforts,
                    ..Default::default()
                },
                value: r.id,
                also: r.aliases,
            }
        })
        .collect()
}

/// In the plugin's helper: what CodeBuddy has, by the window's sign-in and
/// environment.
fn list_here() -> Result<Value, String> {
    let Install::Found(codebuddy) = on_path("codebuddy") else {
        return Err("CodeBuddy Code isn't installed where Imbo can find it.".into());
    };
    let cmd = Command::new(codebuddy);
    mods::listed(cmd, "get_available_models", "rawModels").map_err(NoModel::said)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_model_that_does_not_say_how_hard_it_can_think_gets_the_usual_ones() {
        let all = choices(json!([
            { "id": "custom-local:big", "name": "Big", "supportsReasoning": true, "aliases": ["big"] },
            { "id": "glm-6", "name": "GLM-6", "supportsReasoning": true,
              "reasoning": { "supportedEfforts": ["low", "high"], "defaultEffort": "high" } },
            { "id": "plain", "name": "Plain" },
            { "id": "off", "name": "Off", "disabled": true },
            "unknown",
        ]));
        let ids: Vec<_> = all.iter().map(|c| c.offer.id.as_str()).collect();
        assert_eq!(ids, ["custom-local:big", "glm-6", "plain"]);
        assert_eq!(all[0].offer.efforts, EFFORTS);
        assert_eq!(all[0].also, ["big"]);
        assert_eq!(all[1].offer.efforts, ["low", "high"]);
        assert!(all[2].offer.efforts.is_empty());
    }
}
