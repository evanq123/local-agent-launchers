//! Presentation order only. Keep the inventory in endpoint order for default selection.
use crate::discovery::ModelInfo;
use std::borrow::Borrow;

#[derive(Eq, Ord, PartialEq, PartialOrd)]
enum Part {
    Number(usize, String),
    Word(String),
}

// Match "Series4" with "Series 4" and order 8B before 32B without parsing floats.
fn natural(text: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        let mut rest = word;
        while let Some(first) = rest.chars().next() {
            let digit = first.is_ascii_digit();
            let end = rest
                .find(|c: char| c.is_ascii_digit() != digit)
                .unwrap_or(rest.len());
            let run = &rest[..end];
            if digit {
                let significant = run.trim_start_matches('0');
                parts.push(Part::Number(significant.len(), significant.to_owned()));
            } else {
                parts.push(Part::Word(run.to_lowercase()));
            }
            rest = &rest[end..];
        }
    }
    parts
}

fn key(model: &ModelInfo) -> impl Ord + use<> {
    let mut fields = model.display_name().split(" · ");
    let title = fields.next().unwrap_or_default();
    let short = title.rsplit('/').next().unwrap_or(title);
    let upstream = model.upstream_id.as_deref().unwrap_or(title);
    let vendor = upstream.rsplit('/').nth(1);
    // A vendor namespace can be repeated in the title, e.g. vendor/Vendor-Family-8B.
    let family = match (vendor, short.split_once('-')) {
        (Some(owner), Some((prefix, rest)))
            if owner.eq_ignore_ascii_case(prefix) && rest.starts_with(char::is_alphabetic) =>
        {
            rest
        }
        _ => short,
    };
    let host = fields
        .next()
        .unwrap_or_else(|| model.id.split('/').next().unwrap_or_default());
    let (engine, quant) = (fields.next(), fields.next());
    (
        !model.listed() || !model.is_available_generation(),
        natural(family),
        natural(model.engine.as_deref().or(engine).unwrap_or_default()),
        natural(model.quant.as_deref().or(quant).unwrap_or_default()),
        natural(host),
        model.id.clone(),
    )
}

pub fn sort_for_display<T: Borrow<ModelInfo>>(models: &mut [T]) {
    models.sort_by_cached_key(|m| key(m.borrow()));
}

pub fn display_order(models: &[ModelInfo]) -> Vec<&ModelInfo> {
    let mut rows: Vec<_> = models.iter().collect();
    sort_for_display(&mut rows);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ModelDefaults;
    use crate::contract::build_orca_picker_payload;

    fn row(id: &str, label: &str) -> ModelInfo {
        let mut m = ModelInfo::synthetic(id, &ModelDefaults::default(), &[]);
        m.name = label.to_owned();
        m
    }

    #[test]
    fn groups_families_then_variants_then_hosts_without_changing_selection() {
        let mut models = vec![
            row("h10/a", "Alpha 4 32B · Host-10 · Server · FP8"),
            row("h2/b", "Alpha4 32B · Host-2 · Server · FP8"),
            row("h3/c", "Alpha 4 8B · Host-3 · Server · FP8"),
            row("h1/d", "vendor/Zulu 1 · Host-1 · Server · BF16"),
            row("h4/e", "Vendor-Alpha-4-32B · Host-4 · Server · BF16"),
            row("a/hidden", "Aardvark"),
        ];
        models[4].upstream_id = Some("org/vendor/Vendor-Alpha-4-32B".into());
        models[5].catalog_visible = Some(false);
        for _ in 0..2 {
            let p =
                build_orca_picker_payload(&models, Some("h10/a"), |id| format!("local/{id}"), true);
            assert_eq!(p.selected, "local/h10/a");
            let ids: Vec<_> = p.models.iter().map(|m| m.id.as_str()).collect();
            assert_eq!(
                ids,
                [
                    "local/h3/c",
                    "local/h4/e",
                    "local/h2/b",
                    "local/h10/a",
                    "local/h1/d"
                ]
            );
            let auto = build_orca_picker_payload(&models, None, str::to_owned, true);
            assert_eq!(auto.selected, "h1/d");
            models.reverse();
        }
    }

    #[test]
    fn listed_generation_models_come_before_unavailable_and_hidden_rows() {
        let mut hidden = row("other", "Example");
        hidden.catalog_visible = Some(false);
        let mut stale = row("old", "Alpha");
        stale.stale = true;
        let rows = [hidden, stale, row("visible", "Zeta")];
        assert_eq!(display_order(&rows)[0].id, "visible");
    }

    #[test]
    fn handles_unstructured_titles_and_equal_labels_deterministically() {
        let models = vec![
            row("b", "Mødel 10"),
            row("a", "Mødel 10"),
            row("c", "mødel 2"),
        ];
        let ids: Vec<_> = display_order(&models)
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(ids, ["c", "a", "b"]);
        assert_eq!(models[0].id, "b");
    }
}
