use chrono::NaiveDate;

use crate::classify::{ESCALATION_MARKER_PREFIX, TRIAGE_NOTICE_PHRASE};
use crate::sd::{ApiUser, Comment};

pub const PROJECT_LINK: &str = "[sd-ticket-escalator|https://github.com/okurz/sd-ticket-escalator]";
pub const SNOOZE_INSTRUCTION: &str =
    "To pause reminders, reply on the request with: don't remind before YYYY-MM-DD";

pub fn parse_directive(body: &str) -> Option<NaiveDate> {
    let normalized = body.replace(['’', '‘'], "'").to_lowercase();
    let tokens = tokenize(&normalized);
    let mut latest = None;
    let mut index = 0;
    while index < tokens.len() {
        if let Some(phrase_end) = directive_phrase_end(&tokens, index)
            && let Some(date) = tokens
                .get(phrase_end)
                .and_then(|token| parse_iso_date(token))
        {
            latest = Some(date);
        }
        index += 1;
    }
    latest
}

fn tokenize(normalized: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in normalized.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            current.push(ch);
        } else if ch == '\'' {
            continue;
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn directive_phrase_end(tokens: &[String], start: usize) -> Option<usize> {
    let first = tokens.get(start)?;
    let mut index =
        if first.as_str() == "do" && tokens.get(start + 1).is_some_and(|word| word == "not") {
            start + 2
        } else if word_matches(first, "dont") {
            start + 1
        } else {
            return None;
        };
    if !tokens
        .get(index)
        .is_some_and(|word| word_matches(word, "remind"))
    {
        return None;
    }
    index += 1;
    if tokens
        .get(index)
        .is_some_and(|word| matches!(word.as_str(), "me" | "us"))
    {
        index += 1;
    }
    if !tokens
        .get(index)
        .is_some_and(|word| word_matches(word, "before"))
    {
        return None;
    }
    Some(index + 1)
}

fn word_matches(actual: &str, expected: &str) -> bool {
    actual == expected
        || (actual.len() >= 4 && expected.len() >= 4 && edit_distance_at_most_one(actual, expected))
}

fn edit_distance_at_most_one(left: &str, right: &str) -> bool {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    if left.len().abs_diff(right.len()) > 1 {
        return false;
    }
    let (mut left_index, mut right_index, mut edits) = (0, 0, 0);
    while left_index < left.len() && right_index < right.len() {
        if left[left_index] == right[right_index] {
            left_index += 1;
            right_index += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        match left.len().cmp(&right.len()) {
            std::cmp::Ordering::Greater => left_index += 1,
            std::cmp::Ordering::Less => right_index += 1,
            std::cmp::Ordering::Equal => {
                left_index += 1;
                right_index += 1;
            }
        }
    }
    edits += (left.len() - left_index) + (right.len() - right_index);
    edits <= 1
}

pub fn latest_snooze_directive(comments: &[Comment], acting_account: &str) -> Option<NaiveDate> {
    let mut sorted: Vec<&Comment> = comments
        .iter()
        .filter(|comment| {
            comment.public
                && !is_acting_account(&comment.author, acting_account)
                && !comment.body.contains(ESCALATION_MARKER_PREFIX)
                && !comment
                    .body
                    .to_ascii_lowercase()
                    .contains(TRIAGE_NOTICE_PHRASE)
        })
        .collect();
    sorted.sort_by_key(|comment| comment.created.millis().unwrap_or_default());
    let mut latest = None;
    for comment in sorted {
        if let Some(date) = parse_directive(&comment.body) {
            latest = Some(date);
        }
    }
    latest
}

pub fn active_snooze_until(
    comments: &[Comment],
    acting_account: &str,
    today: NaiveDate,
) -> Option<NaiveDate> {
    latest_snooze_directive(comments, acting_account).filter(|date| *date > today)
}

pub fn automated_footer() -> String {
    format!("{PROJECT_LINK}\n{SNOOZE_INSTRUCTION}")
}

fn parse_iso_date(token: &str) -> Option<NaiveDate> {
    let bytes = token.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    if !bytes
        .iter()
        .enumerate()
        .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())
    {
        return None;
    }
    NaiveDate::parse_from_str(token, "%Y-%m-%d").ok()
}

fn is_acting_account(author: &ApiUser, acting_account: &str) -> bool {
    if acting_account.trim().is_empty() {
        return false;
    }
    [
        &author.email_address,
        &author.name,
        &author.display_name,
        &author.key,
    ]
    .into_iter()
    .any(|value| value.eq_ignore_ascii_case(acting_account))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sd::{ApiTimestamp, ApiUser};

    fn user(name: &str) -> ApiUser {
        ApiUser {
            name: name.to_owned(),
            email_address: name.to_owned(),
            display_name: name.to_owned(),
            ..ApiUser::default()
        }
    }

    fn comment(id: &str, author: &str, millis: i64, public: bool, body: &str) -> Comment {
        Comment {
            id: id.to_owned(),
            public,
            author: user(author),
            body: body.to_owned(),
            created: ApiTimestamp {
                epoch_millis: Some(millis),
                iso8601: String::new(),
            },
        }
    }

    fn date(raw: &str) -> NaiveDate {
        NaiveDate::parse_from_str(raw, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn parses_case_insensitive_directive_inside_comment_text() {
        let parsed = parse_directive("Thanks. DON'T REMIND BEFORE 2027-01-15 please.");
        assert_eq!(parsed, Some(date("2027-01-15")));
        let parsed = parse_directive("We can wait; don’t remind before 2027-02-01");
        assert_eq!(parsed, Some(date("2027-02-01")));
        let parsed = parse_directive("don't remind before: *2027-03-01*");
        assert_eq!(parsed, Some(date("2027-03-01")));
    }

    #[test]
    fn parses_fuzzy_directive_variants() {
        for (body, expected) in [
            ("Please do not remind me before 2027-04-01", "2027-04-01"),
            ("dont remind before 2027-04-02", "2027-04-02"),
            ("do not remind us before 2027-04-03", "2027-04-03"),
            ("don't remid before 2027-04-04", "2027-04-04"),
            ("don't remind befor 2027-04-05", "2027-04-05"),
            ("don’t  remind\n me\tbefore 2027-04-06", "2027-04-06"),
            ("DON'T REMIND ME BEFORE 2027-04-07", "2027-04-07"),
        ] {
            assert_eq!(parse_directive(body), Some(date(expected)), "body: {body}");
        }
    }

    #[test]
    fn rejects_invalid_dates_placeholders_and_incomplete_directives() {
        for body in [
            "Reply on the request with: don't remind before YYYY-MM-DD",
            "don't remind before 2027-02-30",
            "don't remind before 2027-13-01",
            "don't remind before 2027-1-5",
            "don't remind before 20270115",
            "don't remind 2027-01-15",
            "don't remind me 2027-01-15",
            "please remind before 2027-01-15",
            "do not forget before 2027-01-15",
        ] {
            assert_eq!(parse_directive(body), None, "body: {body}");
        }
    }

    #[test]
    fn latest_valid_directive_in_a_comment_wins() {
        let body = "don't remind before 2027-01-15; invalid don't remind before 2027-02-30; DON'T REMIND BEFORE 2027-02-01";
        assert_eq!(parse_directive(body), Some(date("2027-02-01")));
    }

    #[test]
    fn latest_valid_human_public_comment_wins() {
        let comments = vec![
            comment(
                "1",
                "requester@example.com",
                1_000,
                true,
                "don't remind before 2027-01-10",
            ),
            comment(
                "2",
                "agent@example.com",
                2_000,
                true,
                "Don't remind before 2027-01-20",
            ),
            comment(
                "3",
                "requester@example.com",
                3_000,
                true,
                "don't remind before 2027-02-30",
            ),
        ];
        assert_eq!(
            latest_snooze_directive(&comments, "bot@example.com"),
            Some(date("2027-01-20"))
        );
    }

    #[test]
    fn ignores_internal_and_bot_authored_comments() {
        let comments = vec![
            comment(
                "1",
                "requester@example.com",
                1_000,
                true,
                "don't remind before 2027-01-10",
            ),
            comment(
                "2",
                "requester@example.com",
                2_000,
                false,
                "don't remind before 2027-01-25",
            ),
            comment(
                "3",
                "bot@example.com",
                3_000,
                true,
                "don't remind before 2027-01-30",
            ),
        ];
        assert_eq!(
            latest_snooze_directive(&comments, "BOT@example.com"),
            Some(date("2027-01-10"))
        );
    }

    #[test]
    fn ignores_triage_notice_and_escalation_marker_comments() {
        let comments = vec![
            comment(
                "1",
                "requester@example.com",
                1_000,
                true,
                "don't remind before 2027-01-10",
            ),
            comment(
                "2",
                "requester@example.com",
                2_000,
                true,
                "The Ticket has been assigned to the responsible Team; don't remind before 2027-01-25",
            ),
            comment(
                "3",
                "requester@example.com",
                3_000,
                true,
                "[sd-ticket-escalator:reminder] don't remind before 2027-01-30",
            ),
        ];
        assert_eq!(
            latest_snooze_directive(&comments, "other@example.com"),
            Some(date("2027-01-10"))
        );
    }

    #[test]
    fn active_snooze_only_applies_until_the_configured_date() {
        let comments = vec![comment(
            "1",
            "requester@example.com",
            1_000,
            true,
            "don't remind before 2027-01-15",
        )];
        let until = date("2027-01-15");
        assert_eq!(
            active_snooze_until(&comments, "bot@example.com", date("2027-01-14")),
            Some(until)
        );
        assert_eq!(
            active_snooze_until(&comments, "bot@example.com", date("2027-01-15")),
            None
        );
        assert_eq!(
            active_snooze_until(&comments, "bot@example.com", date("2027-01-16")),
            None
        );
    }

    #[test]
    fn expired_latest_directive_does_not_fall_back_to_an_older_future_one() {
        let comments = vec![
            comment(
                "1",
                "requester@example.com",
                1_000,
                true,
                "don't remind before 2027-01-20",
            ),
            comment(
                "2",
                "requester@example.com",
                2_000,
                true,
                "don't remind before 2027-01-10",
            ),
        ];
        assert_eq!(
            active_snooze_until(&comments, "bot@example.com", date("2027-01-12")),
            None
        );
    }

    #[test]
    fn footer_contains_project_link_and_snooze_instruction() {
        let footer = automated_footer();
        assert!(footer.contains(PROJECT_LINK));
        assert!(footer.contains(SNOOZE_INSTRUCTION));
        assert!(footer.contains("To pause reminders"));
        assert!(footer.contains("don't remind before YYYY-MM-DD"));
    }
}
