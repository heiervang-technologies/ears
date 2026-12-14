//! Correction phrases: said on their own, right after the words they fix,
//! they rewrite what was just typed.
//!
//! One small grammar, so there is little to remember: **what to do**, then
//! optionally **how much**.
//!
//! | say | does | "fore grounder" becomes |
//! |---|---|---|
//! | no spaces, no space, in one word, as one word, join that | join | foregrounder |
//! | with dashes, hyphenate, kebab case | join with `-` | fore-grounder |
//! | with underscores, snake case | join with `_` | fore_grounder |
//! | camel case | | foreGrounder |
//! | pascal case | | ForeGrounder |
//! | capitalize that, cap that | first letter up | Fore grounder |
//! | title case | each word's first letter up | Fore Grounder |
//! | all caps, uppercase that | | FORE GROUNDER |
//! | lowercase that, no caps | | fore grounder |
//! | no punctuation | drop `. , ! ? ; :` | |
//! | change that to WORDS, make that WORDS | replace it with WORDS | |
//!
//! How much: nothing (the last thing said; for the joins, the last two words
//! when that was a longer sentence), "that" (the last thing said), or a
//! count, "last three" / "three words" / "three": "no spaces three" joins the
//! last three words. Deleting stays where it was: "scratch that", "back N",
//! "backtrack" ([`crate::commands`]).
//!
//! Verbs that are also ordinary words ("capitalize", "join", "lowercase")
//! need their object ("capitalize that"), so dictating the word alone still
//! types it.

/// What to do to the words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Join with this separator ("" for no spaces).
    Join(&'static str),
    Camel,
    Pascal,
    Capitalize,
    Title,
    Upper,
    Lower,
    /// Drop sentence punctuation.
    Strip,
    /// Replace the words with these.
    Replace(String),
}

/// How much of what was typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The last utterance; for a join, its last two words when it was
    /// longer than [`WHOLE_UTTERANCE`] words.
    Auto,
    /// The last utterance, whole.
    That,
    /// The last N words.
    Words(usize),
}

/// A join takes a whole utterance of up to this many words ("fore ground
/// er"), else its last two.
pub const WHOLE_UTTERANCE: usize = 3;
/// The most words a count can reach back.
pub const MAX_WORDS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewrite {
    pub op: Op,
    pub scope: Scope,
}

impl Rewrite {
    /// Short name for logs and events: "rewrite:join", "rewrite:camel".
    pub fn label(&self) -> String {
        let op = match &self.op {
            Op::Join("") => "join",
            Op::Join("-") => "dashes",
            Op::Join("_") => "underscores",
            Op::Join(_) => "join",
            Op::Camel => "camel",
            Op::Pascal => "pascal",
            Op::Capitalize => "capitalize",
            Op::Title => "title",
            Op::Upper => "upper",
            Op::Lower => "lower",
            Op::Strip => "strip",
            Op::Replace(_) => "replace",
        };
        format!("rewrite:{op}")
    }

    /// Whether this is one of the joins (their [`Scope::Auto`] differs).
    pub fn joins(&self) -> bool {
        matches!(self.op, Op::Join(_) | Op::Camel | Op::Pascal)
    }
}

/// Phrases that are commands whole, with no object needed.
/// A phrase and the operation it names.
type Entry = (&'static str, fn() -> Op);

const STANDALONE: &[Entry] = &[
    ("no spaces", || Op::Join("")),
    ("no space", || Op::Join("")),
    ("in one word", || Op::Join("")),
    ("as one word", || Op::Join("")),
    ("with dashes", || Op::Join("-")),
    ("with hyphens", || Op::Join("-")),
    ("hyphenate", || Op::Join("-")),
    ("kebab case", || Op::Join("-")),
    ("with underscores", || Op::Join("_")),
    ("snake case", || Op::Join("_")),
    ("camel case", || Op::Camel),
    ("pascal case", || Op::Pascal),
    ("title case", || Op::Title),
    ("all caps", || Op::Upper),
    ("no caps", || Op::Lower),
    ("no punctuation", || Op::Strip),
];

/// Verbs that are words too: only with an object ("that", "it", a count).
const NEEDS_OBJECT: &[Entry] = &[
    ("join", || Op::Join("")),
    ("capitalize", || Op::Capitalize),
    ("capitalise", || Op::Capitalize),
    ("cap", || Op::Capitalize),
    ("uppercase", || Op::Upper),
    ("upper case", || Op::Upper),
    ("lowercase", || Op::Lower),
    ("lower case", || Op::Lower),
];

/// The phrases said whole (for ending an utterance early on them).
pub fn phrases() -> Vec<String> {
    let mut out: Vec<String> = STANDALONE.iter().map(|(p, _)| p.to_string()).collect();
    for (verb, _) in NEEDS_OBJECT {
        out.push(format!("{verb} that"));
        out.push(format!("{verb} it"));
    }
    out
}

fn count(word: &str) -> Option<usize> {
    let n = match word {
        "one" | "won" => 1,
        "two" | "to" | "too" => 2,
        "three" => 3,
        "four" | "for" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" | "ate" => 8,
        "nine" => 9,
        "ten" => 10,
        digits => digits.parse().ok()?,
    };
    (1..=MAX_WORDS).contains(&n).then_some(n)
}

/// The scope in what follows the verb: "", "that", "it", "last three",
/// "three words", "the last three words", "three".
fn scope(rest: &[&str]) -> Option<Scope> {
    let rest: Vec<&str> = rest
        .iter()
        .copied()
        .filter(|w| !matches!(*w, "the" | "last" | "words" | "word"))
        .collect();
    match rest.as_slice() {
        [] => Some(Scope::Auto),
        ["that"] | ["it"] | ["this"] => Some(Scope::That),
        [n] => count(n).map(Scope::Words),
        _ => None,
    }
}

/// The correction `said` asks for (`said` normalized as
/// [`crate::commands::normalize`] does it; `heard` as transcribed, for the
/// words of a replacement).
pub fn parse(said: &str, heard: &str) -> Option<Rewrite> {
    let words: Vec<&str> = said.split(' ').filter(|w| !w.is_empty()).collect();
    // "change that to WORDS", "make that WORDS", "replace that with WORDS"
    for (head, glue) in [
        (&["change", "that"][..], Some("to")),
        (&["change", "it"][..], Some("to")),
        (&["make", "that"][..], None),
        (&["make", "it"][..], None),
        (&["replace", "that"][..], Some("with")),
        (&["correct", "that"][..], Some("to")),
    ] {
        if words.len() > head.len() && words[..head.len()] == *head {
            let skip = head.len() + usize::from(glue.is_some_and(|g| words[head.len()] == g));
            if skip >= words.len() {
                continue;
            }
            // The replacement as heard, keeping its case and punctuation.
            let raw: Vec<&str> = heard.split_whitespace().collect();
            let text = if raw.len() == words.len() {
                raw[skip..].join(" ")
            } else {
                words[skip..].join(" ")
            };
            return Some(Rewrite {
                op: Op::Replace(text),
                scope: Scope::That,
            });
        }
    }
    let try_list = |list: &[Entry], object: bool| {
        for (phrase, op) in list {
            let p: Vec<&str> = phrase.split(' ').collect();
            if words.len() >= p.len() && words[..p.len()] == *p {
                let rest = &words[p.len()..];
                if object && rest.is_empty() {
                    continue;
                }
                if let Some(scope) = scope(rest) {
                    return Some(Rewrite { op: op(), scope });
                }
            }
        }
        None
    };
    try_list(STANDALONE, false).or_else(|| try_list(NEEDS_OBJECT, true))
}

fn cap(word: &str) -> String {
    let mut c = word.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Split off sentence punctuation at the very end ("grounder." -> "grounder", ".").
fn tail(text: &str) -> (&str, &str) {
    let body = text.trim_end_matches(|c: char| !c.is_alphanumeric());
    (body, &text[body.len()..])
}

/// `core` (the words, no outer whitespace) rewritten.
pub fn apply(op: &Op, core: &str) -> String {
    let (body, end) = tail(core);
    let parts = |s: &str| -> Vec<String> {
        s.split(|c: char| c.is_whitespace() || c == '-' || c == '_')
            .map(|w| w.trim_matches([',', ';', ':']).to_string())
            .filter(|w| !w.is_empty())
            .collect()
    };
    match op {
        Op::Join(sep) => {
            let words: Vec<String> = body
                .split_whitespace()
                .map(|w| {
                    let w = w.trim_end_matches([',', ';', ':']);
                    if sep.is_empty() {
                        w.replace('-', "")
                    } else {
                        w.to_string()
                    }
                })
                .collect();
            format!("{}{end}", words.join(sep))
        }
        Op::Camel | Op::Pascal => {
            let words = parts(body);
            let mut out = String::new();
            for (i, w) in words.iter().enumerate() {
                let lower = w.to_lowercase();
                if i == 0 && *op == Op::Camel {
                    out.push_str(&lower);
                } else {
                    out.push_str(&cap(&lower));
                }
            }
            format!("{out}{end}")
        }
        Op::Capitalize => cap(core),
        Op::Title => core.split(' ').map(cap).collect::<Vec<_>>().join(" "),
        Op::Upper => core.to_uppercase(),
        Op::Lower => core.to_lowercase(),
        Op::Strip => core
            .chars()
            .filter(|c| !matches!(c, '.' | ',' | '!' | '?' | ';' | ':'))
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        Op::Replace(text) => text.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(said: &str) -> Option<Rewrite> {
        parse(&crate::commands::normalize(said), said)
    }

    #[test]
    fn standalone_phrases() {
        assert_eq!(p("No spaces.").unwrap().op, Op::Join(""));
        assert_eq!(p("no space").unwrap().scope, Scope::Auto);
        assert_eq!(p("in one word").unwrap().op, Op::Join(""));
        assert_eq!(p("Snake case").unwrap().op, Op::Join("_"));
        assert_eq!(p("with dashes").unwrap().op, Op::Join("-"));
        assert_eq!(p("camel case").unwrap().op, Op::Camel);
        assert_eq!(p("All caps!").unwrap().op, Op::Upper);
        assert_eq!(p("no punctuation").unwrap().op, Op::Strip);
    }

    #[test]
    fn scopes() {
        assert_eq!(p("no spaces three").unwrap().scope, Scope::Words(3));
        assert_eq!(
            p("no spaces last three words").unwrap().scope,
            Scope::Words(3)
        );
        assert_eq!(p("snake case the last 4").unwrap().scope, Scope::Words(4));
        assert_eq!(p("camel case that").unwrap().scope, Scope::That);
        assert_eq!(p("no spaces eleven"), None);
        assert_eq!(p("no spaces in my code please"), None);
    }

    #[test]
    fn ordinary_words_stay_words() {
        for said in [
            "capitalize",
            "join",
            "lowercase",
            "cap",
            "one",
            "no",
            "spaces",
        ] {
            assert_eq!(p(said), None, "{said}");
        }
        assert_eq!(p("Capitalize that.").unwrap().op, Op::Capitalize);
        assert_eq!(p("join it").unwrap().scope, Scope::That);
        assert_eq!(p("lowercase two").unwrap().scope, Scope::Words(2));
        assert_eq!(p("I want to join the team"), None);
    }

    #[test]
    fn replacement_keeps_what_was_heard() {
        let r = p("Change that to GitHub.").unwrap();
        assert_eq!(r.op, Op::Replace("GitHub.".into()));
        assert_eq!(r.scope, Scope::That);
        assert_eq!(
            p("make that foo bar").unwrap().op,
            Op::Replace("foo bar".into())
        );
        assert_eq!(p("change that"), None);
        assert_eq!(p("change that to"), None);
    }

    #[test]
    fn rewrites() {
        assert_eq!(apply(&Op::Join(""), "fore grounder."), "foregrounder.");
        assert_eq!(apply(&Op::Join(""), "Git Hub"), "GitHub");
        assert_eq!(
            apply(&Op::Join("-"), "dark mode toggle"),
            "dark-mode-toggle"
        );
        assert_eq!(apply(&Op::Join("_"), "user id,"), "user_id,");
        assert_eq!(apply(&Op::Camel, "User ID count"), "userIdCount");
        assert_eq!(apply(&Op::Pascal, "http client."), "HttpClient.");
        assert_eq!(apply(&Op::Camel, "snake_case-ish"), "snakeCaseIsh");
        assert_eq!(apply(&Op::Capitalize, "hello there"), "Hello there");
        assert_eq!(apply(&Op::Title, "hello there"), "Hello There");
        assert_eq!(apply(&Op::Upper, "api key"), "API KEY");
        assert_eq!(apply(&Op::Lower, "LOUD Words"), "loud words");
        assert_eq!(apply(&Op::Strip, "well, okay."), "well okay");
        assert_eq!(apply(&Op::Replace("x".into()), "y"), "x");
    }

    #[test]
    fn every_listed_phrase_parses() {
        for phrase in phrases() {
            assert!(p(&phrase).is_some(), "{phrase}");
        }
    }
}
