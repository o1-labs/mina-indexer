//! Rejects deeply nested queries before they are parsed.
//!
//! The GraphQL parser recurses once per nested list, object value and
//! selection set, and the depth limits are checked only after parsing.
//! [NestingLimit] measures the nesting of the query text first, which takes no
//! recursion, and refuses a query nested deeper than [MAX_QUERY_NESTING]
//! without parsing it.

use async_graphql::{
    extensions::{Extension, ExtensionContext, ExtensionFactory, NextParseQuery},
    parser::types::ExecutableDocument,
    ServerError, ServerResult, Variables,
};
use std::sync::Arc;

/// The deepest nesting of `{`, `[` and `(` a query may have. Real queries stay
/// far below it (the default depth limit is 20 fields).
pub const MAX_QUERY_NESTING: usize = 128;

/// Brackets that open a selection set, a list and an argument list or input
/// object
const OPENING_BRACKETS: [u8; 3] = [b'{', b'[', b'('];

/// Brackets that close what [OPENING_BRACKETS] open
const CLOSING_BRACKETS: [u8; 3] = [b'}', b']', b')'];

/// Starts a comment, which runs to the end of the line
const COMMENT: u8 = b'#';

/// Ends a comment and a string
const LINE_FEED: u8 = b'\n';

/// Ends a comment
const CARRIAGE_RETURN: u8 = b'\r';

/// Starts and ends a string
const QUOTE: u8 = b'"';

/// Escapes the character after it in a string
const ESCAPE: u8 = b'\\';

/// Starts and ends a block string
const BLOCK_QUOTE: &[u8] = b"\"\"\"";

/// A block quote inside a block string, which does not end it
const ESCAPED_BLOCK_QUOTE: &[u8] = b"\\\"\"\"";

/// The deepest nesting of `{`, `[` and `(` in a query, outside strings, block
/// strings and comments, where brackets are text and nest nothing
pub fn nesting(query: &str) -> usize {
    let text = query.as_bytes();
    let (mut depth, mut deepest, mut at) = (0usize, 0usize, 0usize);

    while at < text.len() {
        let byte = text[at];

        at = if text[at..].starts_with(BLOCK_QUOTE) {
            skip_block_string(text, at)
        } else if byte == QUOTE {
            skip_string(text, at)
        } else if byte == COMMENT {
            skip_comment(text, at)
        } else {
            if OPENING_BRACKETS.contains(&byte) {
                depth += 1;
                deepest = deepest.max(depth);
            } else if CLOSING_BRACKETS.contains(&byte) {
                depth = depth.saturating_sub(1);
            }
            at + 1
        };
    }
    deepest
}

/// Skips the comment starting at `at`, returning the index of the line
/// terminator that ends it
fn skip_comment(text: &[u8], mut at: usize) -> usize {
    while at < text.len() && text[at] != LINE_FEED && text[at] != CARRIAGE_RETURN {
        at += 1;
    }
    at
}

/// Skips the string starting at `at`, returning the index after the quote or
/// line feed that ends it. An escaped quote does not end it.
fn skip_string(text: &[u8], mut at: usize) -> usize {
    at += 1;
    while at < text.len() && text[at] != QUOTE && text[at] != LINE_FEED {
        at += if text[at] == ESCAPE { 2 } else { 1 };
    }
    at + 1
}

/// Skips the block string starting at `at`, returning the index after the
/// block quote that ends it. An escaped block quote does not end it.
fn skip_block_string(text: &[u8], mut at: usize) -> usize {
    at += BLOCK_QUOTE.len();
    while at < text.len() && !text[at..].starts_with(BLOCK_QUOTE) {
        at += if text[at..].starts_with(ESCAPED_BLOCK_QUOTE) {
            ESCAPED_BLOCK_QUOTE.len()
        } else {
            1
        };
    }
    at + BLOCK_QUOTE.len()
}

/// Schema extension: refuses a query nested deeper than [MAX_QUERY_NESTING]
/// before the parser sees it
pub struct NestingLimit;

impl ExtensionFactory for NestingLimit {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(NestingLimit)
    }
}

#[async_graphql::async_trait::async_trait]
impl Extension for NestingLimit {
    async fn parse_query(
        &self,
        ctx: &ExtensionContext<'_>,
        query: &str,
        variables: &Variables,
        next: NextParseQuery<'_>,
    ) -> ServerResult<ExecutableDocument> {
        if nesting(query) > MAX_QUERY_NESTING {
            return Err(ServerError::new(
                format!("the query is nested deeper than {MAX_QUERY_NESTING} brackets"),
                None,
            ));
        }
        next.run(ctx, query, variables).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_query_has_the_nesting_of_its_selection_sets() {
        assert_eq!(nesting("{ version }"), 1);
        assert_eq!(nesting("{ blocks(limit: 1) { stateHash } }"), 2);
    }

    #[test]
    fn every_kind_of_bracket_counts() {
        // selection set, arguments, input object, list
        assert_eq!(nesting("{ blocks(query: { a: [1] }) { x } }"), 4);
    }

    #[test]
    fn the_deepest_point_counts_not_the_total() {
        assert_eq!(nesting("{ a { b } c { d } e { f } }"), 2);
    }

    #[test]
    fn deep_values_are_measured_without_recursion() {
        let deep = format!(
            "{{ a(x: {}1{}) }}",
            "[".repeat(100_000),
            "]".repeat(100_000)
        );
        assert_eq!(nesting(&deep), 100_002);
    }

    #[test]
    fn brackets_in_a_string_do_not_count() {
        assert_eq!(nesting(r#"{ a(memo: "[[[[{{{{") }"#), 2);
    }

    #[test]
    fn an_escaped_quote_does_not_end_a_string() {
        assert_eq!(nesting(r#"{ a(memo: "\"[[[[\"") }"#), 2);
        assert_eq!(nesting(r#"{ a(memo: "\\") { b } }"#), 2);
    }

    #[test]
    fn brackets_in_a_block_string_do_not_count() {
        assert_eq!(nesting("{ a(memo: \"\"\"[[[\n{{{\"\"\") }"), 2);
    }

    #[test]
    fn an_escaped_triple_quote_does_not_end_a_block_string() {
        assert_eq!(nesting("{ a(memo: \"\"\" \\\"\"\" [[[[ \"\"\") }"), 2);
    }

    #[test]
    fn an_empty_string_is_not_a_block_string() {
        assert_eq!(nesting(r#"{ a(memo: "") { b } }"#), 2);
    }

    #[test]
    fn brackets_in_a_comment_do_not_count() {
        assert_eq!(nesting("{ # [[[[{{{{\n version }"), 1);
        assert_eq!(nesting("{ # [[[[{{{{\r version }"), 1);
    }

    #[test]
    fn a_quote_in_a_comment_does_not_start_a_string() {
        assert_eq!(nesting("# \"\n{ [[[ }"), 4);
    }

    #[test]
    fn a_string_ends_at_a_line_break() {
        // not a valid string; the parser stops there, the brackets after it
        // count
        assert_eq!(nesting("{ a(x: \"open\n[[[ }"), 5);
    }

    #[test]
    fn unbalanced_closing_brackets_do_not_wrap_around() {
        assert_eq!(nesting("}}}]]])))"), 0);
        assert_eq!(nesting("}}} { [ }"), 2);
    }
}
