pub use pgpaint_sql_lexer::{StatementSpan, split_statements};
pub(super) use pgpaint_sql_lexer::{Token, TokenKind, tokenize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementClass {
    Query,
    Dml,
    Ddl,
    Transaction,
    Session,
    Other,
}

/// How a batch has to run so that a read-only profile cannot write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOnlyExecution {
    /// One statement that cannot change its own transaction mode.
    Plain,
    /// Statements that can share one read-only transaction opened by the gateway.
    Transaction,
    /// The batch controls transactions itself; the mode is checked before each statement.
    Checked,
}

/// Picks the read-only execution for a batch.
#[must_use]
pub fn read_only_execution(statements: &[StatementSpan<'_>]) -> ReadOnlyExecution {
    if statements
        .iter()
        .any(|statement| controls_transaction(statement.text))
    {
        ReadOnlyExecution::Checked
    } else if statements.len() > 1
        || statements
            .iter()
            .any(|statement| may_commit_internally(statement.text))
    {
        ReadOnlyExecution::Transaction
    } else {
        ReadOnlyExecution::Plain
    }
}

/// Whether the statement can end or re-configure the surrounding transaction.
fn controls_transaction(stmt: &str) -> bool {
    let Some(tokens) = tokenize(stmt) else {
        return false;
    };
    match classify_statement(&tokens, 0, true) {
        StatementClass::Transaction => true,
        // SET TRANSACTION ..., SET transaction_read_only = ...
        StatementClass::Session => tokens.iter().any(|token| {
            token
                .text
                .trim_matches('"')
                .to_ascii_lowercase()
                .starts_with("transaction")
        }),
        // PREPARE TRANSACTION
        _ => tokens.first().is_some_and(|token| token.is_word("PREPARE")),
    }
}

/// DO and CALL may COMMIT inside their body when they run outside a transaction block.
#[must_use]
pub fn may_commit_internally(stmt: &str) -> bool {
    tokenize(stmt).is_some_and(|tokens| {
        tokens
            .first()
            .is_some_and(|token| token.is_word("DO") || token.is_word("CALL"))
    })
}

/// Classifies the leading operation in a statement, including the command after CTEs.
#[must_use]
pub fn classify(stmt: &str) -> StatementClass {
    let Some(tokens) = tokenize(stmt) else {
        return StatementClass::Other;
    };
    classify_statement(&tokens, 0, true)
}

pub(super) fn classify_statement(
    tokens: &[Token<'_>],
    start: usize,
    explain_allowed: bool,
) -> StatementClass {
    let Some(command) = command_index(tokens, start) else {
        return StatementClass::Other;
    };
    if tokens.get(start).is_some_and(|token| token.is_word("WITH"))
        && cte_contains_dml(tokens, start)
    {
        return StatementClass::Dml;
    }
    classify_command(tokens, command, explain_allowed)
}

pub(super) fn command_index(tokens: &[Token<'_>], mut index: usize) -> Option<usize> {
    if tokens.get(index)?.is_word("WITH") {
        index += 1;
        if tokens
            .get(index)
            .is_some_and(|token| token.is_word("RECURSIVE"))
        {
            index += 1;
        }
        loop {
            if !tokens.get(index).is_some_and(is_identifier) {
                return None;
            }
            index += 1;
            if tokens.get(index).is_some_and(|token| token.is_symbol("(")) {
                index = after_group(tokens, index)?;
            }
            if !tokens.get(index).is_some_and(|token| token.is_word("AS")) {
                return None;
            }
            index += 1;
            if tokens.get(index).is_some_and(|token| token.is_word("NOT")) {
                index += 1;
                if !tokens
                    .get(index)
                    .is_some_and(|token| token.is_word("MATERIALIZED"))
                {
                    return None;
                }
                index += 1;
            } else if tokens
                .get(index)
                .is_some_and(|token| token.is_word("MATERIALIZED"))
            {
                index += 1;
            }
            if !tokens.get(index).is_some_and(|token| token.is_symbol("(")) {
                return None;
            }
            index = after_group(tokens, index)?;
            if tokens.get(index).is_some_and(|token| token.is_symbol(",")) {
                index += 1;
            } else {
                break;
            }
        }
    }
    (index < tokens.len()).then_some(index)
}

fn cte_contains_dml(tokens: &[Token<'_>], start: usize) -> bool {
    let mut index = start + 1;
    if tokens
        .get(index)
        .is_some_and(|token| token.is_word("RECURSIVE"))
    {
        index += 1;
    }
    loop {
        if !tokens.get(index).is_some_and(is_identifier) {
            return false;
        }
        index += 1;
        if tokens.get(index).is_some_and(|token| token.is_symbol("(")) {
            let Some(after_columns) = after_group(tokens, index) else {
                return false;
            };
            index = after_columns;
        }
        if !tokens.get(index).is_some_and(|token| token.is_word("AS")) {
            return false;
        }
        index += 1;
        if tokens.get(index).is_some_and(|token| token.is_word("NOT")) {
            index += 1;
            if !tokens
                .get(index)
                .is_some_and(|token| token.is_word("MATERIALIZED"))
            {
                return false;
            }
            index += 1;
        } else if tokens
            .get(index)
            .is_some_and(|token| token.is_word("MATERIALIZED"))
        {
            index += 1;
        }
        if !tokens.get(index).is_some_and(|token| token.is_symbol("(")) {
            return false;
        }
        let body_start = index + 1;
        let Some(after_body) = after_group(tokens, index) else {
            return false;
        };
        if command_index(tokens, body_start).is_some_and(|body_command| {
            tokens.get(body_command).is_some_and(|token| {
                ["INSERT", "UPDATE", "DELETE", "MERGE", "COPY"]
                    .iter()
                    .any(|word| token.is_word(word))
            })
        }) {
            return true;
        }
        index = after_body;
        if tokens.get(index).is_some_and(|token| token.is_symbol(",")) {
            index += 1;
        } else {
            return false;
        }
    }
}

pub(super) fn is_identifier(token: &Token<'_>) -> bool {
    matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
}

pub(super) fn after_group(tokens: &[Token<'_>], open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if token.is_symbol("(") {
            depth += 1;
        } else if token.is_symbol(")") {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(index + 1);
            }
        }
    }
    None
}

pub(super) fn classify_command(
    tokens: &[Token<'_>],
    command: usize,
    explain_allowed: bool,
) -> StatementClass {
    let Some(token) = tokens.get(command) else {
        return StatementClass::Other;
    };
    if token.is_word("EXPLAIN") && explain_allowed {
        // EXPLAIN without ANALYZE is always read-only; ANALYZE inherits the target class.
        let analyze = explain_has_analyze(tokens, command);
        if !analyze {
            return StatementClass::Query;
        }
        let target = explain_target_start(tokens, command);
        return target.map_or(StatementClass::Other, |target| {
            classify_statement(tokens, target, false)
        });
    }
    if ["SELECT", "VALUES", "TABLE", "SHOW"]
        .iter()
        .any(|word| token.is_word(word))
    {
        StatementClass::Query
    } else if ["INSERT", "UPDATE", "DELETE", "MERGE", "COPY"]
        .iter()
        .any(|word| token.is_word(word))
    {
        StatementClass::Dml
    } else if [
        "CREATE", "ALTER", "DROP", "TRUNCATE", "COMMENT", "GRANT", "REVOKE", "RENAME",
    ]
    .iter()
    .any(|word| token.is_word(word))
    {
        StatementClass::Ddl
    } else if [
        "BEGIN",
        "START",
        "COMMIT",
        "END",
        "ROLLBACK",
        "ABORT",
        "SAVEPOINT",
        "RELEASE",
    ]
    .iter()
    .any(|word| token.is_word(word))
    {
        StatementClass::Transaction
    } else if ["SET", "RESET", "DISCARD"]
        .iter()
        .any(|word| token.is_word(word))
    {
        StatementClass::Session
    } else {
        StatementClass::Other
    }
}

/// PostgreSQL applies EXPLAIN options in order, so the last ANALYZE decides.
pub(super) fn explain_has_analyze(tokens: &[Token<'_>], explain: usize) -> bool {
    let mut index = explain + 1;
    if tokens.get(index).is_some_and(|token| token.is_symbol("(")) {
        let Some(end) = after_group(tokens, index) else {
            return false;
        };
        let options = &tokens[index + 1..end - 1];
        if let Some(analyze) = options.iter().rposition(|token| token.is_word("ANALYZE")) {
            return !options
                .get(analyze + 1)
                .is_some_and(|token| token.is_word("FALSE"));
        }
        index = end;
    }
    tokens
        .get(index)
        .is_some_and(|token| token.is_word("ANALYZE"))
}

fn explain_target_start(tokens: &[Token<'_>], explain: usize) -> Option<usize> {
    let mut index = explain + 1;
    if tokens.get(index).is_some_and(|token| token.is_symbol("(")) {
        index = after_group(tokens, index)?;
    }
    while tokens.get(index).is_some_and(|token| {
        token.is_word("ANALYZE")
            || token.is_word("VERBOSE")
            || token.is_word("COSTS")
            || token.is_word("BUFFERS")
            || token.is_word("TIMING")
            || token.is_word("SUMMARY")
            || token.is_word("SETTINGS")
            || token.is_word("WAL")
            || token.is_word("FORMAT")
    }) {
        index += 1;
        if tokens.get(index).is_some_and(|token| {
            token.is_word("TRUE")
                || token.is_word("FALSE")
                || token.is_word("JSON")
                || token.is_word("TEXT")
                || token.is_word("XML")
                || token.is_word("YAML")
        }) {
            index += 1;
        }
    }
    (index < tokens.len()).then_some(index)
}

#[cfg(test)]
mod tests {
    use super::{
        ReadOnlyExecution, StatementClass, classify, read_only_execution, split_statements,
    };

    #[test]
    fn classifies_with_and_explain_statements() {
        let cases = [
            (
                "WITH c AS (SELECT 1) SELECT * FROM c",
                StatementClass::Query,
            ),
            (
                "WITH c AS (SELECT 1) UPDATE t SET x = 2",
                StatementClass::Dml,
            ),
            ("WITH c AS (SELECT 1) DELETE FROM t", StatementClass::Dml),
            (
                "WITH removed AS (DELETE FROM t RETURNING id) SELECT id FROM removed",
                StatementClass::Dml,
            ),
            ("VALUES (1)", StatementClass::Query),
            ("EXPLAIN SELECT 1", StatementClass::Query),
            ("EXPLAIN (ANALYZE true) DELETE FROM t", StatementClass::Dml),
            (
                "EXPLAIN (ANALYZE true) WITH gone AS (DELETE FROM t RETURNING id) SELECT * FROM gone",
                StatementClass::Dml,
            ),
            (
                "EXPLAIN WITH gone AS (DELETE FROM t RETURNING id) SELECT * FROM gone",
                StatementClass::Query,
            ),
            (
                "EXPLAIN (ANALYZE false) UPDATE t SET x = 2",
                StatementClass::Query,
            ),
            // PostgreSQL uses the last value of a repeated option.
            (
                "EXPLAIN (ANALYZE false, ANALYZE true) DELETE FROM t",
                StatementClass::Dml,
            ),
            (
                "EXPLAIN (ANALYZE, ANALYZE false) DELETE FROM t",
                StatementClass::Query,
            ),
            ("SET search_path = public", StatementClass::Session),
            ("CREATE TABLE t (id int)", StatementClass::Ddl),
        ];
        for (sql, expected) in cases {
            assert_eq!(classify(sql), expected, "{sql}");
        }
    }

    #[test]
    fn read_only_execution_follows_transaction_control() {
        use ReadOnlyExecution::{Checked, Plain, Transaction};
        let cases = [
            ("SELECT 1", Plain),
            ("VACUUM", Plain),
            ("SET search_path = public", Plain),
            ("SELECT 1; SELECT 'COMMIT'", Transaction),
            ("DO $$ BEGIN COMMIT; END $$", Transaction),
            ("/* x */ call refresh()", Transaction),
            ("SELECT 1; COMMIT", Checked),
            ("BEGIN READ WRITE", Checked),
            ("SET TRANSACTION READ WRITE; SELECT 1", Checked),
            (
                "SET LOCAL \"transaction_read_only\" = off; SELECT 1",
                Checked,
            ),
            ("SELECT 1; PREPARE TRANSACTION 'x'", Checked),
        ];
        for (sql, expected) in cases {
            assert_eq!(
                read_only_execution(&split_statements(sql)),
                expected,
                "{sql}"
            );
        }
    }

    #[test]
    fn malformed_sql_is_classified_without_panicking() {
        assert_eq!(classify("SELECT 'unterminated"), StatementClass::Other);
        assert_eq!(split_statements("SELECT 'unterminated; SELECT 2").len(), 1);
    }
}
