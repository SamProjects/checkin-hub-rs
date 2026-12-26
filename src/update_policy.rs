use crate::web::release_version;

const AUTO_SAFE_MARKER: &str = "<!-- checkin-hub:auto-safe -->";

/// Returns why a release needs human review, or `None` for an automatically safe patch.
pub fn review_reason(current: &str, latest: &str, notes: &str) -> Option<&'static str> {
    immediate_review_reason(current, latest, notes)
        .or_else(|| (!has_auto_safe_marker(notes)).then_some("发布说明未明确标记兼容，需人工确认"))
}

pub fn immediate_review_reason(current: &str, latest: &str, notes: &str) -> Option<&'static str> {
    let Some((current, latest)) = release_version(current).zip(release_version(latest)) else {
        return Some("版本格式无法确认，需人工核对发布说明");
    };
    if current[..2] != latest[..2] {
        return Some("跨版本系列，需按发布说明手动升级");
    }
    if latest[2].checked_sub(1) != Some(current[2]) {
        return Some("目标版本并非紧邻补丁，需人工核对发布说明");
    }
    if needs_migration_review(notes) {
        return Some("发布说明包含破坏性变更、迁移或不兼容提示，需人工确认");
    }
    None
}

fn needs_migration_review(notes: &str) -> bool {
    const CHINESE_WARNINGS: &[&str] = &[
        "破坏性",
        "迁移",
        "不兼容",
        "兼容性变更",
        "手动升级",
        "数据丢失",
    ];
    const ENGLISH_WARNINGS: &[&str] = &[
        "breaking",
        "migrate",
        "migrates",
        "migrated",
        "migrating",
        "migration",
        "migrations",
        "incompatible",
        "incompatibility",
        "incompatibilities",
    ];
    const ENGLISH_PHRASES: &[&str] = &[
        "not compatible",
        "manual upgrade",
        "manual intervention",
        "data loss",
    ];

    if CHINESE_WARNINGS
        .iter()
        .any(|warning| notes.contains(warning))
    {
        return true;
    }
    let notes = notes.to_ascii_lowercase();
    let words: Vec<_> = notes
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    words.iter().any(|word| ENGLISH_WARNINGS.contains(word))
        || ENGLISH_PHRASES.iter().any(|phrase| {
            let phrase: Vec<_> = phrase.split_ascii_whitespace().collect();
            words.windows(phrase.len()).any(|window| window == phrase)
        })
}

fn has_auto_safe_marker(notes: &str) -> bool {
    let mut fence = None;
    for line in notes.lines() {
        let trimmed = line.trim();
        if let Some((character, length)) = fence {
            if trimmed.len() >= length && trimmed.chars().all(|ch| ch == character) {
                fence = None;
            }
        } else if let Some(character @ ('`' | '~')) = trimmed.chars().next() {
            let length = trimmed.chars().take_while(|&ch| ch == character).count();
            if length >= 3 {
                fence = Some((character, length));
            }
        } else if trimmed == AUTO_SAFE_MARKER && !line.starts_with('\t') {
            let indentation = line.len() - line.trim_start_matches(' ').len();
            if indentation < 4 {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_a_standalone_marker_and_adjacent_patch_in_the_same_series() {
        let notes = format!("小幅修复\r\n  {AUTO_SAFE_MARKER}\r\n");
        assert_eq!(review_reason("0.3.9", "v0.3.10", &notes), None);
        for (current, latest) in [
            ("0.3.9", "v0.3.11"),
            ("0.3.9", "v0.4.0"),
            ("0.3.9", "v0.3.9"),
            ("0.3.9", "v0.3.8"),
            ("0.3.9", "v0.3.10-rc.1"),
            ("0.3.18446744073709551615", "v0.3.0"),
        ] {
            assert!(review_reason(current, latest, &notes).is_some());
        }
        for notes in [
            "小幅修复".to_owned(),
            format!("内嵌 {AUTO_SAFE_MARKER}"),
            format!("> {AUTO_SAFE_MARKER}"),
            format!("    {AUTO_SAFE_MARKER}"),
            format!("```md\n{AUTO_SAFE_MARKER}\n```"),
            format!("~~~md\n{AUTO_SAFE_MARKER}\n~~~"),
        ] {
            assert!(review_reason("0.3.9", "v0.3.10", &notes).is_some());
        }
    }

    #[test]
    fn warnings_take_precedence_over_an_explicit_compatibility_marker() {
        for warning in [
            "破坏性变更",
            "数据需迁移",
            "与旧配置不兼容",
            "BREAKING CHANGES",
            "Database migrations",
            "Incompatibility with earlier configurations",
            "Not **compatible** with old databases",
            "Manual upgrade required",
        ] {
            let notes = format!("{AUTO_SAFE_MARKER}\n{warning}");
            assert_eq!(
                review_reason("0.3.9", "v0.3.10", &notes),
                Some("发布说明包含破坏性变更、迁移或不兼容提示，需人工确认"),
            );
        }
    }
}
