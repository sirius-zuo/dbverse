use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StatementSafety {
    ReadOnly,
    Mutating,
    Ambiguous,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementClassification {
    pub safety: StatementSafety,
    pub reason: String,
}

pub fn classify_sql(sql: &str) -> StatementClassification {
    use sqlparser::{dialect::GenericDialect, tokenizer::{Token, Tokenizer}};

    let tokens = match Tokenizer::new(&GenericDialect, sql).tokenize() {
        Ok(tokens) => tokens,
        Err(_) => return StatementClassification {
            safety: StatementSafety::Ambiguous,
            reason: "The SQL could not be classified.".into(),
        },
    };
    let meaningful: Vec<_> = tokens.iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect();
    let mut statements = meaningful.split(|token| matches!(token, Token::SemiColon))
        .filter(|tokens| !tokens.is_empty());
    let Some(statement) = statements.next() else {
        return StatementClassification {
            safety: StatementSafety::Empty,
            reason: "No SQL was provided.".into(),
        };
    };
    if statements.next().is_some() {
        return StatementClassification {
            safety: StatementSafety::Ambiguous,
            reason: "Multiple statements require confirmation before execution.".into(),
        };
    }

    let word = |token: &Token| match token {
        Token::Word(word) if word.quote_style.is_none() => word.value.to_ascii_lowercase(),
        _ => String::new(),
    };
    let first = word(statement[0]);
    let mutating = |word: &str| matches!(
        word, "insert" | "update" | "delete" | "create" | "alter" | "drop" | "truncate"
            | "grant" | "revoke" | "vacuum" | "replace" | "merge" | "copy" | "call" | "attach" | "detach"
    );
    let contains_write = statement.iter().any(|token| {
        let value = word(token);
        mutating(&value) || value == "into"
    });

    if mutating(&first) || (matches!(first.as_str(), "select" | "with" | "explain") && contains_write) {
        StatementClassification {
            safety: StatementSafety::Mutating,
            reason: "This statement contains a clause that may modify the database.".into(),
        }
    } else if matches!(first.as_str(), "select" | "with" | "explain" | "show")
        || (first == "pragma" && statement.len() == 2) {
        StatementClassification {
            safety: StatementSafety::ReadOnly,
            reason: "The statement appears to be read-only.".into(),
        }
    } else {
        StatementClassification {
            safety: StatementSafety::Ambiguous,
            reason: "This statement requires confirmation.".into(),
        }
    }
}

pub fn classify_cypher(cypher: &str) -> StatementClassification {
    let trimmed = cypher.trim();
    if trimmed.is_empty() {
        return StatementClassification {
            safety: StatementSafety::Empty,
            reason: "No Cypher was provided.".to_string(),
        };
    }

    let statement_count = trimmed
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .count();

    if statement_count > 1 {
        return StatementClassification {
            safety: StatementSafety::Ambiguous,
            reason: "Multiple statements require confirmation before execution.".to_string(),
        };
    }

    let first_word = trimmed
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();

    let mutating = matches!(
        first_word.as_str(),
        "create" | "merge" | "delete" | "detach" | "set" | "remove" | "drop" | "call"
    );

    if mutating {
        StatementClassification {
            safety: StatementSafety::Mutating,
            reason: format!("Statements starting with `{first_word}` may modify the database."),
        }
    } else if matches!(first_word.as_str(), "match" | "return" | "with" | "unwind" | "show") {
        StatementClassification {
            safety: StatementSafety::ReadOnly,
            reason: "The statement appears to be read-only.".to_string(),
        }
    } else {
        StatementClassification {
            safety: StatementSafety::Ambiguous,
            reason: format!("Statements starting with `{first_word}` need confirmation."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{classify_cypher, classify_sql, StatementSafety};

    #[test]
    fn classifies_select_as_read_only() {
        let result = classify_sql("select * from users");
        assert_eq!(result.safety, StatementSafety::ReadOnly);
    }

    #[test]
    fn classifies_insert_as_mutating() {
        let result = classify_sql("insert into users(id) values (1)");
        assert_eq!(result.safety, StatementSafety::Mutating);
    }

    #[test]
    fn classifies_multi_statement_as_ambiguous() {
        let result = classify_sql("select * from users; delete from users;");
        assert_eq!(result.safety, StatementSafety::Ambiguous);
    }

    #[test]
    fn ignores_semicolons_in_literals_and_comments_for_sql_safety() {
        assert_eq!(
            classify_sql("-- ignored ;\n SELECT 'one;two', $tag$three;four$tag$;").safety,
            StatementSafety::ReadOnly
        );
        assert_eq!(
            classify_sql("WITH target AS (SELECT 1) UPDATE fixture SET value = 2").safety,
            StatementSafety::Mutating
        );
        assert_eq!(
            classify_sql("SELECT value INTO copy FROM fixture").safety,
            StatementSafety::Mutating
        );
    }

    #[test]
    fn classifies_blank_sql_as_empty() {
        let result = classify_sql("  \n  ");
        assert_eq!(result.safety, StatementSafety::Empty);
    }

    #[test]
    fn classifies_match_as_read_only() {
        let result = classify_cypher("MATCH (n:Person) RETURN n");
        assert_eq!(result.safety, StatementSafety::ReadOnly);
    }

    #[test]
    fn classifies_return_unwind_with_show_as_read_only() {
        for cypher in ["RETURN 1", "UNWIND [1,2] AS x RETURN x", "WITH 1 AS x RETURN x", "SHOW DATABASES"] {
            let result = classify_cypher(cypher);
            assert_eq!(result.safety, StatementSafety::ReadOnly, "expected read-only for: {cypher}");
        }
    }

    #[test]
    fn classifies_create_as_mutating() {
        let result = classify_cypher("CREATE (n:Person {name: 'Alice'})");
        assert_eq!(result.safety, StatementSafety::Mutating);
    }

    #[test]
    fn classifies_merge_delete_detach_set_remove_drop_call_as_mutating() {
        for cypher in [
            "MERGE (n:Person {id: 1})",
            "DELETE n",
            "DETACH DELETE n",
            "SET n.name = 'x'",
            "REMOVE n.name",
            "DROP INDEX foo",
            "CALL db.labels()",
        ] {
            let result = classify_cypher(cypher);
            assert_eq!(result.safety, StatementSafety::Mutating, "expected mutating for: {cypher}");
        }
    }

    #[test]
    fn classifies_multi_statement_cypher_as_ambiguous() {
        let result = classify_cypher("MATCH (n) RETURN n; MATCH (m) RETURN m;");
        assert_eq!(result.safety, StatementSafety::Ambiguous);
    }

    #[test]
    fn classifies_blank_cypher_as_empty() {
        let result = classify_cypher("   \n  ");
        assert_eq!(result.safety, StatementSafety::Empty);
    }

    #[test]
    fn classifies_unknown_leading_keyword_as_ambiguous() {
        let result = classify_cypher("EXPLAIN MATCH (n) RETURN n");
        assert_eq!(result.safety, StatementSafety::Ambiguous);
    }
}
