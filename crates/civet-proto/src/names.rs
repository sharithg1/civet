//! Names for worktrees (and their branches) nobody named: two random words,
//! `brisk-otter`. The task shows as the thread's title; a name cut from its
//! text read badly and ran long. Shared by the app and `civet handoff`.

use crate::keys::random_bytes;

const ADJECTIVES: [&str; 64] = [
    "amber", "bold", "brave", "breezy", "bright", "brisk", "calm", "chilly", "clever", "cosmic",
    "cozy", "crisp", "curious", "dapper", "daring", "deft", "eager", "early", "fancy", "fleet",
    "fluffy", "fresh", "gentle", "giant", "glad", "golden", "grand", "happy", "hardy", "hidden",
    "honest", "humble", "jolly", "keen", "kind", "lively", "lucky", "lunar", "mellow", "merry",
    "mighty", "misty", "nimble", "noble", "patient", "plucky", "polite", "proud", "quick", "quiet",
    "rapid", "rustic", "shiny", "silent", "silver", "sleek", "snowy", "solar", "steady", "sunny",
    "swift", "tidy", "vivid", "witty",
];

const ANIMALS: [&str; 64] = [
    "badger", "beaver", "bison", "bobcat", "camel", "caribou", "cheetah", "condor", "cougar",
    "coyote", "crane", "cricket", "dingo", "dolphin", "eagle", "egret", "falcon", "ferret",
    "finch", "fox", "gazelle", "gecko", "gibbon", "hare", "hawk", "heron", "ibex", "iguana",
    "jackal", "jaguar", "koala", "lemur", "leopard", "lynx", "magpie", "marmot", "marten",
    "meerkat", "mongoose", "moose", "narwhal", "ocelot", "orca", "osprey", "otter", "owl", "panda",
    "panther", "pelican", "penguin", "puffin", "quail", "rabbit", "raven", "salmon", "seal",
    "sparrow", "stork", "tapir", "tiger", "toucan", "walrus", "weasel", "wombat",
];

/// A random `adjective-animal` name: a valid branch and directory name.
pub fn worktree_name() -> String {
    let mut b = [0u8; 2];
    // Without randomness every name is the same one: callers go past taken
    // names anyway.
    let _ = random_bytes(&mut b);
    let pick = |words: &[&'static str; 64], b: u8| words[usize::from(b) % words.len()];
    format!("{}-{}", pick(&ADJECTIVES, b[0]), pick(&ANIMALS, b[1]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn names_are_two_plain_words() {
        for words in [&ADJECTIVES, &ANIMALS] {
            assert_eq!(words.iter().collect::<HashSet<_>>().len(), 64);
            assert!(
                words
                    .iter()
                    .all(|w| w.bytes().all(|c| c.is_ascii_lowercase()))
            );
        }
        let names: HashSet<String> = (0..50).map(|_| worktree_name()).collect();
        assert!(names.len() > 1);
        for n in names {
            let (a, b) = n.split_once('-').unwrap();
            assert!(ADJECTIVES.contains(&a) && ANIMALS.contains(&b), "{n}");
        }
    }
}
