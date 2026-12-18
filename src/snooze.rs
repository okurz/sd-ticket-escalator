use chrono::NaiveDate;

use crate::classify::{ESCALATION_MARKER_PREFIX, TRIAGE_NOTICE_PHRASE};
use crate::sd::{ApiUser, Comment};

pub const PROJECT_LINK: &str = "[sd-ticket-escalator|https://github.com/okurz/sd-ticket-escalator]";
pub const SNOOZE_INSTRUCTION: &str = "Reply on the request with: don't remind before YYYY-MM-DD";

const DIRECTIVE_PHRASE: &str = "don't remind before";

pub fn parse_directive(body: &str) -> Option<NaiveDate> {
    let normalized = body.replace('’', "'").to_lowercase();
    let mut latest = None;
    let mut search_from = 0;
    while let Some(relative) = normalized[search_from..].find(DIRECTIVE_PHRASE) {
        let phrase_end = search_from + relative + DIRECTIVE_PHRASE.len();
        let token: String = normalized[phrase_end..]
            .trim_start_matches(|ch: char| {
                ch.is_whitespace() || matches!(ch, ':' | '*' | '_' | '(' | '`')
            })
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
            .collect();
        if let Some(date) = parse_iso_date(&token) {
            latest = Some(date);
        }
        search_from = phrase_end;
    }
    latest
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
    fn rejects_invalid_dates_placeholders_and_incomplete_directives() {
        for body in [
            "Reply on the request with: don't remind before YYYY-MM-DD",
            "don't remind before 2027-02-30",
            "don't remind before 2027-13-01",
            "don't remind before 2027-1-5",
            "don't remind before 20270115",
            "don't remind 2027-01-15",
            "please remind before 2027-01-15",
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
        assert!(footer.contains("don't remind before YYYY-MM-DD"));
    }
}
