//! [`resolve_model`] resolves a user-supplied model string against the live
//! model catalog. [`resolve_fast_model`] selects an allowed lower-cost fast
//! model for tiered subagents such as `Explore`.

use sawyer_ai::Model;

use crate::model_scope::ModelScope;

/// Resolve `input` to a concrete [`Model`]. `Ok(model)` on success; `Err(msg)` —
/// a human-readable "not found" listing the available models — on failure.
///
/// Order: an exact `provider/modelId` match first, then a fuzzy score over every
/// model (exact id/full = 100; substring = 60 + tightness; name substring = 40 +
/// tightness; all-query-parts-present = 20). The best score ≥ 20 wins.
pub fn resolve_model(input: &str, catalog: &[Model]) -> Result<Model, String> {
    let query = input.to_ascii_lowercase();

    // Exact `provider/modelId`.
    if input.contains('/') {
        if let Some(m) = catalog
            .iter()
            .find(|m| format!("{}/{}", m.provider, m.id).eq_ignore_ascii_case(input))
        {
            return Ok(m.clone());
        }
    }

    // Fuzzy.
    let mut best: Option<(&Model, f64)> = None;
    for m in catalog {
        let id = m.id.to_ascii_lowercase();
        let full = format!("{}/{}", m.provider, m.id).to_ascii_lowercase();
        let name = m.name.to_ascii_lowercase();
        let score = score(&query, &id, &full, &name, &m.provider.to_ascii_lowercase());
        if score > 0.0 && best.is_none_or(|(_, b)| score > b) {
            best = Some((m, score));
        }
    }

    if let Some((m, score)) = best {
        if score >= 20.0 {
            return Ok(m.clone());
        }
    }

    let list = catalog
        .iter()
        .map(|m| format!("  {}/{}", m.provider, m.id))
        .collect::<Vec<_>>()
        .join("\n");
    Err(format!(
        "Model not found: \"{input}\".\n\nAvailable models:\n{list}"
    ))
}

/// Scores a candidate model against `query`. The first matching tier wins.
fn score(query: &str, id: &str, full: &str, name: &str, provider: &str) -> f64 {
    if id == query || full == query {
        return 100.0;
    }
    if id.contains(query) || full.contains(query) {
        return 60.0 + (query.len() as f64 / id.len().max(1) as f64) * 30.0;
    }
    if name.contains(query) {
        return 40.0 + (query.len() as f64 / name.len().max(1) as f64) * 20.0;
    }
    let all_parts = query
        .split([' ', '-', '/'])
        .filter(|p| !p.is_empty())
        .all(|p| id.contains(p) || name.contains(p) || provider.contains(p));
    if all_parts {
        20.0
    } else {
        0.0
    }
}

/// Coarse cost tier used to ensure fast-tier resolution only picks a cheaper
/// model than the parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CostTier {
    Fast = 0,
    Mid = 1,
    High = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelFamily {
    Anthropic,
    OpenAi,
    Google,
    Other,
}

#[derive(Clone, Copy)]
enum FastCandidate {
    Prefix(&'static str),
    GeminiFlash,
}

const ANTHROPIC_FAST: &[FastCandidate] = &[
    FastCandidate::Prefix("claude-haiku-4-5-20251001"),
    FastCandidate::Prefix("claude-haiku-4-5"),
    FastCandidate::Prefix("claude-haiku"),
    FastCandidate::Prefix("claude-3-5-haiku"),
    FastCandidate::Prefix("claude-3-haiku"),
];

const OPENAI_FAST: &[FastCandidate] = &[
    FastCandidate::Prefix("gpt-6-luna"),
    FastCandidate::Prefix("gpt-6.1-terra"),
    FastCandidate::Prefix("gpt-5.6-luna"),
    FastCandidate::Prefix("gpt-5.4-mini"),
    FastCandidate::Prefix("gpt-5-mini"),
    FastCandidate::Prefix("gpt-4o-mini"),
];

const OPENAI_MID_FAST: &[FastCandidate] = &[
    FastCandidate::Prefix("gpt-6.1-sol"),
    FastCandidate::Prefix("gpt-6-sol"),
];

const GOOGLE_FAST: &[FastCandidate] = &[FastCandidate::GeminiFlash];

/// Select a lower-cost fast model from `catalog` for a tiered subagent.
///
/// The search prefers models from the parent's model family first, then checks
/// other available providers. Every candidate must pass `scope` and sit in a
/// strictly lower cost tier than `parent`. Returns `None` if the parent is
/// already fast or no eligible candidate exists.
pub fn resolve_fast_model(parent: &Model, catalog: &[Model], scope: &ModelScope) -> Option<Model> {
    let parent_tier = model_cost_tier(parent);
    if parent_tier == CostTier::Fast {
        return None;
    }

    let same_family: &[&[FastCandidate]] = match model_family(parent) {
        ModelFamily::Anthropic => &[ANTHROPIC_FAST],
        ModelFamily::OpenAi => &[OPENAI_FAST, OPENAI_MID_FAST],
        ModelFamily::Google => &[GOOGLE_FAST],
        ModelFamily::Other => &[],
    };
    for group in same_family {
        if let Some(found) = pick_candidate(group, parent, parent_tier, catalog, scope) {
            return Some(found);
        }
    }

    // Fall back across available providers when the parent's family has no
    // eligible lower-cost model in the live catalog.
    for group in [ANTHROPIC_FAST, OPENAI_FAST, GOOGLE_FAST, OPENAI_MID_FAST] {
        if let Some(found) = pick_candidate(group, parent, parent_tier, catalog, scope) {
            return Some(found);
        }
    }

    None
}

fn pick_candidate(
    candidates: &[FastCandidate],
    parent: &Model,
    parent_tier: CostTier,
    catalog: &[Model],
    scope: &ModelScope,
) -> Option<Model> {
    for candidate in candidates {
        let mut best: Option<(&Model, u8)> = None;
        for model in catalog {
            if !is_eligible_fast_candidate(model, parent, parent_tier, scope) {
                continue;
            }
            if !matches_candidate(model, *candidate) {
                continue;
            }
            let rank = affinity_rank(model, parent);
            if best.is_none_or(|(_, best_rank)| rank < best_rank) {
                best = Some((model, rank));
            }
        }
        if let Some((model, _)) = best {
            return Some(model.clone());
        }
    }
    None
}

fn is_eligible_fast_candidate(
    candidate: &Model,
    parent: &Model,
    parent_tier: CostTier,
    scope: &ModelScope,
) -> bool {
    if candidate.provider == parent.provider && candidate.id == parent.id {
        return false;
    }
    if !scope.allows(candidate) {
        return false;
    }
    if model_cost_tier(candidate) >= parent_tier {
        return false;
    }
    if parent.cost.input > 0.0
        && candidate.cost.input > 0.0
        && candidate.cost.input >= parent.cost.input
    {
        return false;
    }
    true
}

/// Prefer entries on the same provider and API as the parent when the catalog
/// contains duplicate entries for the same model id.
fn affinity_rank(candidate: &Model, parent: &Model) -> u8 {
    match (
        candidate.provider == parent.provider,
        candidate.api == parent.api,
    ) {
        (true, true) => 0,
        (true, false) => 1,
        (false, true) => 2,
        (false, false) => 3,
    }
}

fn matches_candidate(model: &Model, candidate: FastCandidate) -> bool {
    let id = normalize_model_id(&model.id);
    match candidate {
        FastCandidate::Prefix(prefix) => id_matches_prefix(&id, prefix),
        FastCandidate::GeminiFlash => id.starts_with("gemini") && id.contains("flash"),
    }
}

/// Strip leading provider segments and Bedrock regional prefixes for matching.
fn normalize_model_id(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let mut id = lower
        .rsplit_once('/')
        .map_or(lower.as_str(), |(_, tail)| tail);
    for geo in [
        "global.", "us.", "eu.", "apac.", "jp.", "au.", "ca.", "us-gov.",
    ] {
        if let Some(rest) = id.strip_prefix(geo) {
            id = rest;
            break;
        }
    }
    for vendor in ["anthropic.", "openai.", "google."] {
        if let Some(rest) = id.strip_prefix(vendor) {
            id = rest;
            break;
        }
    }
    id.to_string()
}

/// Match `prefix` on a segment boundary (`-`, `:`, or end of string) so
/// `gpt-5` does not match `gpt-5.5`.
fn id_matches_prefix(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-') || rest.starts_with(':'))
}

fn model_family(model: &Model) -> ModelFamily {
    let id = normalize_model_id(&model.id);
    let provider = model.provider.to_ascii_lowercase();
    if id.starts_with("claude") || provider == "anthropic" {
        ModelFamily::Anthropic
    } else if id.starts_with("gpt-")
        || id_matches_prefix(&id, "o1")
        || id_matches_prefix(&id, "o3")
        || id_matches_prefix(&id, "o4")
        || provider == "openai"
    {
        ModelFamily::OpenAi
    } else if id.starts_with("gemini") || provider == "google" {
        ModelFamily::Google
    } else {
        ModelFamily::Other
    }
}

fn model_cost_tier(model: &Model) -> CostTier {
    let id = normalize_model_id(&model.id);

    if id_matches_prefix(&id, "claude-haiku")
        || id_matches_prefix(&id, "claude-3-5-haiku")
        || id_matches_prefix(&id, "claude-3-haiku")
        || id_matches_prefix(&id, "gpt-6-luna")
        || id_matches_prefix(&id, "gpt-6.1-terra")
        || id_matches_prefix(&id, "gpt-5.6-luna")
        || id_matches_prefix(&id, "gpt-5.4-mini")
        || id_matches_prefix(&id, "gpt-5.4-nano")
        || id_matches_prefix(&id, "gpt-5-mini")
        || id_matches_prefix(&id, "gpt-5-nano")
        || id_matches_prefix(&id, "gpt-4o-mini")
        || id_matches_prefix(&id, "o4-mini")
        || id_matches_prefix(&id, "o3-mini")
        || id_matches_prefix(&id, "o1-mini")
        || (id.starts_with("gemini") && id.contains("flash"))
    {
        return CostTier::Fast;
    }

    if id_matches_prefix(&id, "claude-sonnet")
        || id_matches_prefix(&id, "gpt-6.1-sol")
        || id_matches_prefix(&id, "gpt-6-sol")
        || id_matches_prefix(&id, "gpt-5.6-terra")
        || id_matches_prefix(&id, "gpt-5.4")
        || id_matches_prefix(&id, "gpt-5.3-codex")
        || id_matches_prefix(&id, "gpt-5.2")
        || id_matches_prefix(&id, "gpt-5.1")
        || id_matches_prefix(&id, "gpt-5")
        || id_matches_prefix(&id, "gpt-4o")
        || id_matches_prefix(&id, "o3")
    {
        return CostTier::Mid;
    }

    CostTier::High
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawyer_ai::{Model, ModelCost};

    fn model(provider: &str, id: &str, name: &str) -> Model {
        Model {
            id: id.to_string(),
            name: name.to_string(),
            api: "sawyer".to_string(),
            provider: provider.to_string(),
            base_url: String::new(),
            reasoning: false,
            thinking_level_map: None,
            input: Vec::new(),
            cost: ModelCost::default(),
            context_window: 8192,
            max_tokens: 4096,
            headers: None,
            compat: None,
        }
    }

    fn catalog() -> Vec<Model> {
        vec![
            model("anthropic", "claude-haiku-4-5-20251001", "Claude Haiku 4.5"),
            model("anthropic", "claude-sonnet-4-6", "Claude Sonnet 4.6"),
            model("openai", "gpt-5.5", "GPT-5.5"),
        ]
    }

    #[test]
    fn exact_provider_slash_id() {
        let m = resolve_model("anthropic/claude-sonnet-4-6", &catalog()).unwrap();
        assert_eq!(m.id, "claude-sonnet-4-6");
    }

    #[test]
    fn fuzzy_haiku_and_sonnet() {
        assert_eq!(
            resolve_model("haiku", &catalog()).unwrap().id,
            "claude-haiku-4-5-20251001"
        );
        assert_eq!(
            resolve_model("sonnet", &catalog()).unwrap().id,
            "claude-sonnet-4-6"
        );
    }

    #[test]
    fn exact_id_without_provider() {
        assert_eq!(resolve_model("gpt-5.5", &catalog()).unwrap().id, "gpt-5.5");
    }

    #[test]
    fn unknown_errors_with_listing() {
        let err = resolve_model("does-not-exist", &catalog()).unwrap_err();
        assert!(err.contains("Model not found"));
        assert!(err.contains("anthropic/claude-haiku-4-5-20251001"));
    }

    /// A newly listed model must not take over a fuzzy name that already
    /// resolved to another model. With Opus 5.5 and the GPT-6 ids listed,
    /// "opus" still resolves to Opus 5, and each new id resolves exactly.
    #[test]
    fn new_ids_resolve_exactly_and_do_not_take_over_fuzzy_names() {
        let catalog = vec![
            model("anthropic", "claude-opus-5", "Claude Opus 5"),
            model("anthropic", "claude-opus-5-5", "Claude Opus 5.5"),
            model("openai", "gpt-5.5", "GPT-5.5"),
            model("openai", "gpt-6-astra", "GPT-6 Astra"),
            model("openai", "gpt-6-sol", "GPT-6 Sol"),
            model("openai", "gpt-6-luna", "GPT-6 Luna"),
        ];
        assert_eq!(resolve_model("opus", &catalog).unwrap().id, "claude-opus-5");
        for id in ["claude-opus-5-5", "gpt-6-astra", "gpt-6-sol", "gpt-6-luna"] {
            assert_eq!(resolve_model(id, &catalog).unwrap().id, id);
        }
        assert_eq!(resolve_model("gpt-5.5", &catalog).unwrap().id, "gpt-5.5");
    }

    #[test]
    fn fast_tier_prefers_same_family_for_expensive_openai_parents() {
        let parent = model("sawyer", "gpt-6.2-astra", "GPT-6.2 Astra");
        let catalog = vec![
            parent.clone(),
            model("sawyer", "claude-haiku-4-5", "Claude Haiku 4.5"),
            model("sawyer", "gpt-6-sol", "GPT-6 Sol"),
            model("sawyer", "gpt-6.1-sol", "GPT-6.1 Sol"),
            model("sawyer", "gpt-6-luna", "GPT-6 Luna"),
        ];
        assert_eq!(
            resolve_fast_model(&parent, &catalog, &ModelScope::AllowAll)
                .unwrap()
                .id,
            "gpt-6-luna"
        );

        // Without Luna or Terra, fall back to Sol on the same family.
        let sol_only = vec![
            parent.clone(),
            model("sawyer", "gpt-6-sol", "GPT-6 Sol"),
            model("sawyer", "gpt-6.1-sol", "GPT-6.1 Sol"),
        ];
        assert_eq!(
            resolve_fast_model(&parent, &sol_only, &ModelScope::AllowAll)
                .unwrap()
                .id,
            "gpt-6.1-sol"
        );

        let gpt6_sol_only = vec![
            model("openai", "gpt-6-astra", "GPT-6 Astra"),
            model("openai", "gpt-6-sol", "GPT-6 Sol"),
        ];
        assert_eq!(
            resolve_fast_model(&gpt6_sol_only[0], &gpt6_sol_only, &ModelScope::AllowAll)
                .unwrap()
                .id,
            "gpt-6-sol"
        );
    }

    #[test]
    fn fast_tier_resolves_anthropic_haiku_across_provider_prefixes() {
        let fable = model("sawyer", "claude-fable-5-1", "Claude Fable 5.1");
        let catalog = vec![
            fable.clone(),
            model("sawyer", "claude-haiku-4-5", "Claude Haiku 4.5"),
            model("sawyer", "gpt-6-luna", "GPT-6 Luna"),
        ];
        assert_eq!(
            resolve_fast_model(&fable, &catalog, &ModelScope::AllowAll)
                .unwrap()
                .id,
            "claude-haiku-4-5"
        );

        let opus = model("anthropic", "claude-opus-5-5", "Claude Opus 5.5");
        let dated_catalog = vec![
            opus.clone(),
            model("anthropic", "claude-haiku-4-5-20251001", "Claude Haiku 4.5"),
        ];
        assert_eq!(
            resolve_fast_model(&opus, &dated_catalog, &ModelScope::AllowAll)
                .unwrap()
                .id,
            "claude-haiku-4-5-20251001"
        );
    }

    #[test]
    fn fast_tier_falls_back_across_providers_when_same_family_absent() {
        let parent = model("openai", "gpt-6.2-astra", "GPT-6.2 Astra");
        let catalog = vec![
            parent.clone(),
            model("anthropic", "claude-haiku-4-5", "Claude Haiku 4.5"),
        ];
        assert_eq!(
            resolve_fast_model(&parent, &catalog, &ModelScope::AllowAll)
                .unwrap()
                .id,
            "claude-haiku-4-5"
        );
    }

    #[test]
    fn fast_tier_never_upgrades_a_fast_or_equal_tier_parent() {
        let luna = model("openai", "gpt-6-luna", "GPT-6 Luna");
        let haiku = model("anthropic", "claude-haiku-4-5", "Claude Haiku 4.5");
        let sol = model("openai", "gpt-6-sol", "GPT-6 Sol");
        let sol61 = model("openai", "gpt-6.1-sol", "GPT-6.1 Sol");
        let catalog = vec![luna.clone(), haiku.clone(), sol.clone(), sol61.clone()];

        assert!(resolve_fast_model(&luna, &catalog, &ModelScope::AllowAll).is_none());
        assert!(resolve_fast_model(&haiku, &catalog, &ModelScope::AllowAll).is_none());

        // Mid-tier Sol does not switch to equal-tier Sol 6.1, but does use Luna.
        let mid_only = vec![sol.clone(), sol61.clone()];
        assert!(resolve_fast_model(&sol, &mid_only, &ModelScope::AllowAll).is_none());
        assert_eq!(
            resolve_fast_model(&sol, &catalog, &ModelScope::AllowAll)
                .unwrap()
                .id,
            "gpt-6-luna"
        );
    }

    #[test]
    fn fast_tier_respects_model_scope_and_reported_cost() {
        let mut parent = model("openai", "gpt-6.2-astra", "GPT-6.2 Astra");
        parent.cost.input = 8.0;
        let mut luna = model("openai", "gpt-6-luna", "GPT-6 Luna");
        luna.cost.input = 0.1;
        let mut sol = model("openai", "gpt-6-sol", "GPT-6 Sol");
        sol.cost.input = 2.0;

        let catalog = vec![parent.clone(), luna.clone(), sol.clone()];
        let (sol_only, _) = ModelScope::from_patterns(Some(&["openai/gpt-6-sol".to_string()]));
        assert_eq!(
            resolve_fast_model(&parent, &catalog, &sol_only).unwrap().id,
            "gpt-6-sol"
        );
        assert!(resolve_fast_model(&parent, &catalog, &ModelScope::DenyAll).is_none());

        // A reported catalog price higher than the parent disqualifies the candidate.
        let mut overpriced = luna;
        overpriced.cost.input = 12.0;
        let bad_price_catalog = vec![parent.clone(), overpriced];
        assert!(resolve_fast_model(&parent, &bad_price_catalog, &ModelScope::AllowAll).is_none());
    }

    #[test]
    fn fast_tier_prefers_matching_provider_and_api_for_duplicate_ids() {
        let mut parent = model("sawyer", "gpt-6.2-astra", "GPT-6.2 Astra");
        parent.api = "openai-responses".to_string();

        let mut other_api = model("sawyer", "gpt-6-luna", "GPT-6 Luna");
        other_api.api = "openai-completions".to_string();

        let mut matching = model("sawyer", "gpt-6-luna", "GPT-6 Luna");
        matching.api = "openai-responses".to_string();

        let picked = resolve_fast_model(
            &parent,
            &[parent.clone(), other_api, matching.clone()],
            &ModelScope::AllowAll,
        )
        .unwrap();
        assert_eq!(picked.api, "openai-responses");
    }
}
