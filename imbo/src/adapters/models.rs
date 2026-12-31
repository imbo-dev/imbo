//! FLOW-MODEL: what a session goes on with when its owner picks another
//! model, or has it think harder or less.

use imbo_proto::api::{Model, ModelOffer, ModelPick};

/// What to set in the tool. Both every time: some keep how hard to think
/// with the model, and would go back to what that had before.
#[derive(Debug, Clone, PartialEq)]
pub struct Pick {
    pub model: ModelOffer,
    /// `None` leaves it to the tool.
    pub effort: Option<String>,
}

/// Why a session's model can't be told or changed: one of
/// [`imbo_proto::api::MODEL_FIXED`] or [`imbo_proto::api::MODEL_FAILS`],
/// and the tool's own words.
#[derive(Debug, Clone, PartialEq)]
pub struct NoModel(pub &'static str, pub Option<String>);

impl NoModel {
    pub fn other(why: impl Into<String>) -> Self {
        Self("other", Some(why.into()))
    }

    /// The start of the tool's own words: some answer with a whole page.
    pub fn words(&self) -> Option<String> {
        let all = self.1.as_deref()?.trim();
        (!all.is_empty()).then(|| all.chars().take(300).collect())
    }

    /// Those, or else a sentence of ours.
    pub fn said(self) -> String {
        let ours = match self.0 {
            "closed" => "The session is closed.",
            "silent" => "The tool didn't answer.",
            "update" => "It takes a newer version of the tool.",
            _ => "The model can't be changed from here.",
        };
        self.words().unwrap_or_else(|| ours.into())
    }
}

/// The words tools have for how hard a model thinks, the least first.
const HARDER: [&str; 10] = [
    "off",
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];

fn rank(effort: &str) -> Option<usize> {
    HARDER.iter().position(|e| *e == effort)
}

/// What a tool lists, as clients show it: each model once, by the name
/// people know it by, and its efforts the least first; words of the tool's
/// own come last, as it has them. With one effort there is nothing to choose.
pub fn tidy(listed: Vec<ModelOffer>) -> Vec<ModelOffer> {
    let mut out: Vec<ModelOffer> = vec![];
    for mut m in listed {
        let pick = ModelPick {
            model: Some(m.id.clone()),
            effort: None,
        };
        if !pick.is_sound() || out.iter().any(|o| o.id == m.id) {
            continue;
        }
        if m.name.is_empty() || m.name == m.id {
            m.name = claude_name(&m.id).unwrap_or_else(|| m.id.clone());
        }
        m.efforts.sort_by_key(|e| rank(e).unwrap_or(HARDER.len()));
        m.efforts.dedup();
        if m.efforts.len() < 2 {
            m.efforts.clear();
        }
        m.effort = m.effort.filter(|e| m.efforts.contains(e));
        out.push(m);
    }
    out
}

/// Tools take any name without a word, so what isn't on offer stops here. A
/// model that can't think as hard as the session did thinks as hard as it
/// can.
pub fn settle(
    offers: &[ModelOffer],
    now: Option<&Model>,
    want: &ModelPick,
) -> Result<Pick, NoModel> {
    let gone = NoModel("gone", None);
    let had = |f: fn(&Model) -> &Option<String>| now.and_then(|n| f(n).as_deref());
    let id = want.model.as_deref().or(had(|n| &n.id));
    let model = offers.iter().find(|m| Some(m.id.as_str()) == id);
    let model = model.ok_or(gone.clone())?;
    let effort = match want.effort.as_deref() {
        Some(e) if model.efforts.iter().any(|o| o == e) => Some(e),
        Some(_) => return Err(gone),
        None => had(|n| &n.effort)
            .and_then(|had| nearest(&model.efforts, had))
            .or(model.effort.as_deref()),
    };
    Ok(Pick {
        effort: effort.map(String::from),
        model: model.clone(),
    })
}

/// The model a task sheet names, by its ID, its name or enough words of
/// either to tell it from the others: `opus`, `gpt-6`. `Err` says what
/// there is instead.
pub fn named(offers: &[ModelOffer], model: &str, effort: Option<&str>) -> Result<Pick, String> {
    let same =
        |m: &&ModelOffer| m.id.eq_ignore_ascii_case(model) || m.name.eq_ignore_ascii_case(model);
    let names = |of: &[&ModelOffer]| {
        let names: Vec<&str> = of.iter().map(|m| m.name.as_str()).collect();
        names.join(", ")
    };
    let found = match offers.iter().find(same) {
        Some(m) => m,
        None => {
            let want = words(model);
            let scored: Vec<(usize, &ModelOffer)> = offers
                .iter()
                .filter_map(|m| {
                    let more = [&m.id, &m.name]
                        .into_iter()
                        .filter_map(|t| beyond(&words(t), &want));
                    Some((more.min()?, m))
                })
                .collect();
            let least = scored.iter().map(|(n, _)| *n).min();
            let best: Vec<&ModelOffer> = scored
                .iter()
                .filter(|(n, _)| Some(*n) == least)
                .map(|(_, m)| *m)
                .collect();
            match best[..] {
                [one] => one,
                [] => {
                    let all: Vec<&ModelOffer> = offers.iter().collect();
                    return Err(format!(
                        "There is no model {model}. There are {}.",
                        names(&all)
                    ));
                }
                _ => return Err(format!("{model} could be {}. Write which.", names(&best))),
            }
        }
    };
    if let Some(e) = effort
        && !found.efforts.iter().any(|o| o == e)
    {
        return Err(match found.efforts.is_empty() {
            true => format!(
                "How hard {} thinks can't be chosen: leave {e} out.",
                found.name
            ),
            false => format!(
                "{} can't think at {e}. It can at {}.",
                found.name,
                found.efforts.join(", ")
            ),
        });
    }
    Ok(Pick {
        effort: effort.map(String::from).or(found.effort.clone()),
        model: found.clone(),
    })
}

/// `claude-opus-5-6` and `Opus5.6` in the pieces people write: letters and
/// numbers apart.
fn words(name: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut last = ' ';
    for c in name.to_lowercase().chars() {
        if c.is_alphanumeric() {
            let number = c.is_ascii_digit() && !last.is_ascii_digit();
            match out.last_mut() {
                Some(w) if last.is_alphanumeric() && !number => w.push(c),
                _ => out.push(c.to_string()),
            }
        }
        last = c;
    }
    out
}

/// How many words `has` has beyond all of `want`. Who writes a version means
/// that one: `sonnet 4` isn't 4.5.
fn beyond(has: &[String], want: &[String]) -> Option<usize> {
    let version = |w: &&String| w.len() < 4 && w.bytes().all(|b| b.is_ascii_digit());
    if want.is_empty() || !want.iter().all(|w| has.contains(w)) {
        return None;
    }
    if want.iter().any(|w| version(&w))
        && !has.iter().filter(version).eq(want.iter().filter(version))
    {
        return None;
    }
    Some(has.len().saturating_sub(want.len()))
}

fn nearest<'a>(efforts: &'a [String], had: &str) -> Option<&'a str> {
    if let Some(same) = efforts.iter().find(|e| *e == had) {
        return Some(same);
    }
    let had = rank(had)?;
    let known = || efforts.iter().filter_map(|e| Some((rank(e)?, e.as_str())));
    let below = known().filter(|(r, _)| *r <= had).max();
    below.or_else(|| known().min()).map(|(_, e)| e)
}

/// The name people know a model by, from an ID such as
/// `claude-opus-5-6[1m]`, or one a cloud wraps it in; `None` for any other
/// maker's.
pub fn claude_name(id: &str) -> Option<String> {
    let (id, long) = match id.strip_suffix("[1m]") {
        Some(id) => (id, true),
        None => (id, false),
    };
    let id = &id[id.find("claude-")? + "claude-".len()..];
    let mut parts = id.split(['-', '@', ':', '.']);
    // Older ones have the version first: `claude-3-7-sonnet`.
    let is_number = |p: &str| p.len() <= 2 && p.parse::<u32>().is_ok();
    let (mut family, mut version) = (None, vec![]);
    for p in parts.by_ref() {
        if is_number(p) && version.len() < 2 {
            version.push(p);
        } else if family.is_none() && p.chars().all(|c| c.is_ascii_alphabetic()) {
            family = Some(p);
        } else {
            break;
        }
    }
    let family = family.filter(|f| !f.is_empty())?;
    let mut name = family[..1].to_uppercase() + &family[1..];
    if !version.is_empty() {
        name = format!("{name} {}", version.join("."));
    }
    if long {
        name += " 1M";
    }
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(id: &str, efforts: &[&str], default: Option<&str>) -> ModelOffer {
        ModelOffer {
            id: id.into(),
            name: id.into(),
            efforts: efforts.iter().map(|e| e.to_string()).collect(),
            effort: default.map(String::from),
            ..Default::default()
        }
    }

    fn on(id: &str, effort: Option<&str>) -> Model {
        Model {
            id: Some(id.into()),
            effort: effort.map(String::from),
            ..Default::default()
        }
    }

    fn pick(model: Option<&str>, effort: Option<&str>) -> ModelPick {
        ModelPick {
            model: model.map(String::from),
            effort: effort.map(String::from),
        }
    }

    #[test]
    fn a_page_of_a_tools_words_is_cut() {
        let no = NoModel::other(format!("\n{}", "错".repeat(4000)));
        assert_eq!(no.said(), "错".repeat(300));
        for words in [None, Some(" \n".to_string())] {
            let silent = NoModel("silent", words);
            assert_eq!(silent.words(), None);
            assert_eq!(silent.said(), "The tool didn't answer.");
        }
    }

    #[test]
    fn another_model_thinks_as_hard_as_before_as_far_as_it_can() {
        let offers = [
            offer("big", &["low", "medium", "high", "xhigh", "max"], None),
            offer("mid", &["low", "medium", "high"], Some("medium")),
            offer("top", &["high", "max"], None),
            offer("plain", &[], None),
            offer("own", &["fast", "deep"], Some("fast")),
        ];
        let go = |had: Option<&str>, to: &str| {
            let now = on("big", had);
            let p = settle(&offers, Some(&now), &pick(Some(to), None)).unwrap();
            assert_eq!(p.model.id, to);
            p.effort
        };
        assert_eq!(go(Some("high"), "mid").as_deref(), Some("high"));
        assert_eq!(go(Some("max"), "mid").as_deref(), Some("high"));
        // Nothing as low as that: the least it has.
        assert_eq!(go(Some("low"), "top").as_deref(), Some("high"));
        assert_eq!(go(Some("max"), "plain"), None);
        // Nobody knows how hard it thought, or what its words compare to.
        assert_eq!(go(None, "mid").as_deref(), Some("medium"));
        assert_eq!(go(None, "big"), None);
        assert_eq!(go(Some("max"), "own").as_deref(), Some("fast"));
    }

    #[test]
    fn what_is_not_on_offer_is_refused_here() {
        let offers = [offer("a", &["low", "high"], None)];
        let gone = Err(NoModel("gone", None));
        let now = on("a", Some("low"));
        let settle = |now: Option<&Model>, m, e| settle(&offers, now, &pick(m, e));
        assert_eq!(settle(Some(&now), Some("b"), None), gone);
        assert_eq!(settle(Some(&now), None, Some("max")), gone);
        assert_eq!(settle(None, None, Some("high")), gone);
        // Its model may be one it was started with by hand.
        assert_eq!(settle(Some(&on("z", None)), None, Some("high")), gone);
        let p = settle(Some(&now), None, Some("high")).unwrap();
        assert_eq!((p.model.id, p.effort), ("a".into(), Some("high".into())));
    }

    #[test]
    fn a_sheet_names_a_model_as_people_write_it() {
        let list = |ids: &[&str]| {
            tidy(
                ids.iter()
                    .map(|id| offer(id, &["low", "high"], Some("low")))
                    .collect(),
            )
        };
        let offers = list(&[
            "claude-opus-5-6",
            "claude-opus-5-6[1m]",
            "claude-sonnet-5-6",
            "claude-haiku-4-5-20251001",
        ]);
        let go = |m: &str, e| named(&offers, m, e).map(|p| (p.model.id, p.effort));
        for (written, id) in [
            ("opus", "claude-opus-5-6"),
            ("Opus 5.6", "claude-opus-5-6"),
            ("opus5.6", "claude-opus-5-6"),
            ("opus 5.6 1m", "claude-opus-5-6[1m]"),
            ("CLAUDE-SONNET-5-6", "claude-sonnet-5-6"),
            ("haiku 4.5", "claude-haiku-4-5-20251001"),
        ] {
            assert_eq!(
                go(written, Some("high")),
                Ok((id.into(), Some("high".into()))),
                "{written}"
            );
        }
        assert_eq!(go("sonnet", None).unwrap().1.as_deref(), Some("low"));
        for wrong in ["opus 5.5", "opus 6.5", "haiku 4", "gpt-6", "-"] {
            let why = go(wrong, None).unwrap_err();
            assert!(why.contains("Sonnet 5.6, Haiku 4.5"), "{why}");
        }
        assert!(go("claude", None).unwrap_err().contains("Write which"));
        assert!(go("opus", Some("max")).unwrap_err().contains("low, high"));
        let gpt = list(&["gpt-6", "gpt-6-mini", "gpt-6.1", "gpt-6-codex"]);
        assert_eq!(named(&gpt, "gpt 6", None).unwrap().model.id, "gpt-6");
        assert_eq!(named(&gpt, "codex", None).unwrap().model.id, "gpt-6-codex");
        let plain = [offer("local", &[], None)];
        assert!(
            named(&plain, "local", Some("high"))
                .unwrap_err()
                .contains("leave high out")
        );
    }

    #[test]
    fn efforts_go_from_the_least_to_the_most() {
        let of = |e: &[&str]| tidy(vec![offer("a", e, None)]).remove(0).efforts;
        assert_eq!(
            of(&["high", "low", "xhigh", "none"]),
            ["none", "low", "high", "xhigh"]
        );
        assert_eq!(of(&["deep", "max", "fast"]), ["max", "deep", "fast"]);
        assert!(of(&["high"]).is_empty());
    }

    #[test]
    fn a_model_is_listed_once_by_the_name_people_know() {
        let mut named = offer("gw/deepseek-v4", &["low", "high"], Some("max"));
        named.name = "DeepSeek V4".into();
        let listed = tidy(vec![
            offer("claude-opus-5-6", &[], None),
            named,
            offer("claude-opus-5-6", &[], None),
            offer("--dangerous", &[], None),
            offer("", &[], None),
            offer("local", &[], None),
        ]);
        let names: Vec<_> = listed.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Opus 5.6", "DeepSeek V4", "local"]);
        assert_eq!(listed[1].effort, None);
    }

    #[test]
    fn claude_models_go_by_the_name_people_know() {
        for (id, name) in [
            ("claude-opus-5-6", "Opus 5.6"),
            ("claude-opus-5-5[1m]", "Opus 5.5 1M"),
            ("claude-haiku-4-5-20251001", "Haiku 4.5"),
            ("claude-sonnet-6", "Sonnet 6"),
            ("claude-3-7-sonnet-20250219", "Sonnet 3.7"),
            ("us.anthropic.claude-opus-5-6-v1:0", "Opus 5.6"),
            ("claude-opus-5-6@20261101", "Opus 5.6"),
            ("anthropic/claude-opus-5.6", "Opus 5.6"),
        ] {
            assert_eq!(claude_name(id).as_deref(), Some(name), "{id}");
        }
        assert_eq!(claude_name("deepseek-chat"), None);
        assert_eq!(claude_name("claude-"), None);
    }
}
