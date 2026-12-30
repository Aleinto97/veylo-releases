//! The macros of `veylo-base` that the compiler wants in a crate of their own.

use proc_macro::{Delimiter, Group, Ident, Span, TokenStream, TokenTree};

/// `#[veylo_base::async_test]`: a test that is an `async fn`. It runs on a runtime of its own, on one thread; with
/// `(timeless)`, on one whose clock stands still, and with `(threads)` on one with four of them.
#[proc_macro_attribute]
pub fn async_test(how: TokenStream, test: TokenStream) -> TokenStream {
    let runtime = match how.to_string().as_str() {
        "" => "alone()",
        "timeless" => "alone_and_timeless()",
        "threads" => "new(4, \"test\").unwrap()",
        _ => return refusal("only `timeless` or `threads` can be said of such a test"),
    };
    let mut test: Vec<TokenTree> = test.into_iter().collect();
    let is = |token: Option<&TokenTree>, word: &str| match token {
        Some(TokenTree::Ident(ident)) => ident.to_string() == word,
        _ => false,
    };
    let at = (0..test.len()).find(|i| is(test.get(*i), "async") && is(test.get(i + 1), "fn"));
    let Some(at) = at else {
        return refusal("an `async_test` is an `async fn`");
    };
    test.remove(at);
    let Some(TokenTree::Group(body)) = test.pop() else {
        return refusal("a test has a body");
    };
    let word = |word: &str| TokenTree::Ident(Ident::new(word, Span::call_site()));
    let work = TokenStream::from_iter([word("async"), word("move"), TokenTree::Group(body)]);
    let mut waits = code(&format!("::veylo_base::task::Runtime::{runtime}.block_on"));
    waits.extend([group(Delimiter::Parenthesis, work)]);
    let mut made = code("#[::core::prelude::v1::test]");
    made.extend(test);
    made.extend([group(Delimiter::Brace, waits)]);
    made
}
fn group(delimiter: Delimiter, inside: TokenStream) -> TokenTree {
    TokenTree::Group(Group::new(delimiter, inside))
}
fn code(text: &str) -> TokenStream {
    text.parse().expect("our own code can be read")
}
fn refusal(why: &str) -> TokenStream {
    code(&format!("compile_error!({why:?});"))
}
