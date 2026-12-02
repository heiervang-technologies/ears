//! "In one word": the compound just said, written as one word.
//!
//! Speech recognition splits words it does not know into words it does
//! ("fore grounder"). Saying "in one word" (or "as one word") right after
//! joins them: "the app is fore grounder in one word" types "the app is
//! foregrounder". Said on its own, as the next utterance, it is a command
//! ([`crate::commands::Command::Join`]) that rewrites the last two words
//! already typed.

/// The phrases, as compared words.
const PHRASES: &[&[&str]] = &[&["in", "one", "word"], &["as", "one", "word"]];

/// Words joined when the phrase ends a longer clause. A clause of up to
/// [`WHOLE_CLAUSE`] words is joined whole ("fore ground er in one word").
const JOINED: usize = 2;
const WHOLE_CLAUSE: usize = 3;

fn key(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Does the whole of `text` say only "in one word"?
pub fn is_phrase(text: &str) -> bool {
    let words: Vec<String> = text.split_whitespace().map(key).collect();
    PHRASES.iter().any(|p| words == *p)
}

/// `words` as one: no spaces or hyphens, each part's case as heard ("Git
/// Hub" is "GitHub"). Sentence punctuation after the last word stays after
/// the joined word.
pub fn joined(words: &[&str]) -> String {
    let mut out = String::new();
    let last = words.len().saturating_sub(1);
    let mut tail = "";
    for (i, word) in words.iter().enumerate() {
        let mut word = *word;
        if i == last {
            let body = word.trim_end_matches(|c: char| !c.is_alphanumeric());
            tail = &word[body.len()..];
            word = body;
        } else {
            word = word.trim_end_matches([',', ';', ':']);
        }
        for part in word.split('-') {
            out.push_str(part);
        }
    }
    out.push_str(tail);
    out
}

/// `text` with each "<compound> in one word" joined. Unchanged if the
/// phrase is not there or has nothing before it.
pub fn join(text: &str) -> String {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let keys: Vec<String> = tokens.iter().map(|t| key(t)).collect();
    let at = (1..tokens.len()).find(|&i| {
        PHRASES.iter().any(|p| {
            keys.len() >= i + p.len()
                && keys[i..i + p.len()]
                    .iter()
                    .zip(p.iter())
                    .all(|(k, w)| k == w)
        })
    });
    let Some(i) = at else {
        return text.to_string();
    };
    let len = 3;
    // The clause the compound ends: back to the previous sentence or comma
    // break (a comma right before the phrase is the phrase's own pause).
    let ends_clause = |t: &str| t.ends_with(['.', ',', '!', '?', ';', ':']);
    let start = (0..i - 1)
        .rev()
        .find(|&j| ends_clause(tokens[j]))
        .map_or(0, |j| j + 1);
    let clause = i - start;
    let n = if clause <= WHOLE_CLAUSE {
        clause
    } else {
        JOINED
    };
    let mut word = joined(&tokens[i - n..i]);
    // The phrase's own closing punctuation ("word.") ends the joined word.
    let phrase_end = tokens[i + len - 1];
    let closing = &phrase_end[phrase_end
        .trim_end_matches(|c: char| !c.is_alphanumeric())
        .len()..];
    word = word.trim_end_matches([',', ';', ':']).to_string();
    if !closing.is_empty() && !word.ends_with(closing) {
        word.push_str(closing);
    }
    let mut out: Vec<String> = tokens[..i - n].iter().map(|t| t.to_string()).collect();
    out.push(word);
    let rest = tokens[i + len..].join(" ");
    if !rest.is_empty() {
        out.push(join(&rest));
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_clause_is_joined_whole() {
        assert_eq!(join("fore grounder in one word"), "foregrounder");
        assert_eq!(join("Fore grounder, in one word."), "Foregrounder.");
        assert_eq!(join("fore ground er as one word"), "foregrounder");
        assert_eq!(join("type-script in one word"), "typescript");
    }

    #[test]
    fn a_long_clause_joins_its_last_two_words() {
        assert_eq!(
            join("The app is called fore grounder in one word."),
            "The app is called foregrounder."
        );
        assert_eq!(
            join("open the fore grounder in one word repo please"),
            "open the foregrounder repo please"
        );
        assert_eq!(
            join("Hello there. Fore grounder in one word, and more."),
            "Hello there. Foregrounder, and more."
        );
    }

    #[test]
    fn acronyms_and_case_are_kept() {
        assert_eq!(join("my GPU box in one word"), "myGPUbox");
        assert_eq!(join("it runs on Git Hub in one word"), "it runs on GitHub");
    }

    #[test]
    fn nothing_to_join() {
        assert_eq!(
            join("in one word, it was great"),
            "in one word, it was great"
        );
        assert_eq!(join("one word is enough"), "one word is enough");
        assert_eq!(join(""), "");
    }

    #[test]
    fn the_phrase_alone() {
        assert!(is_phrase("In one word."));
        assert!(is_phrase("as one word"));
        assert!(!is_phrase("in one word please"));
        assert_eq!(joined(&["fore", "grounder."]), "foregrounder.");
        assert_eq!(joined(&["Git", "Hub"]), "GitHub");
    }
}
