//! The graph questions, one file each under `queries/`, built into the
//! library so the same text runs here and with `relate query --read-only`.

/// One graph question: its title, its file under `queries/`, and its Cypher.
#[non_exhaustive]
pub struct Question {
    pub title: &'static str,
    pub file: &'static str,
    pub cypher: &'static str,
}

/// Question 1: the meals each bought lot fed, through leftover chains of any length.
pub const GROCERY_LOOP: Question = Question {
    title: "Follow the grocery loop",
    file: "queries/1-grocery-loop.cypher",
    cypher: include_str!("../queries/1-grocery-loop.cypher"),
};
/// Question 2: for each lot due soon, what in stock pairs with it and the slots still missing.
pub const USE_IT_UP: Question = Question {
    title: "Use it up",
    file: "queries/2-use-it-up.cypher",
    cypher: include_str!("../queries/2-use-it-up.cypher"),
};
/// Question 3: each trip's spend, carried through lots and leftovers to eaten, binned or still kept.
pub const FOLLOW_THE_DOLLAR: Question = Question {
    title: "Follow the dollar",
    file: "queries/3-follow-the-dollar.cypher",
    cypher: include_str!("../queries/3-follow-the-dollar.cypher"),
};
/// Question 4: the lots one planned meal holds, need by need: what cancelling it frees.
pub const CANCEL_A_MEAL: Question = Question {
    title: "Cancel a meal",
    file: "queries/4-cancel-a-meal.cypher",
    cypher: include_str!("../queries/4-cancel-a-meal.cypher"),
};
/// Question 5: the path behind one suggestion, over strong pairing links.
pub const WHY_THIS_SUGGESTION: Question = Question {
    title: "Why this suggestion",
    file: "queries/5-why-this-suggestion.cypher",
    cypher: include_str!("../queries/5-why-this-suggestion.cypher"),
};
/// Question 6: for one need of a planned meal, the lots in stock that could take its place.
pub const SUBSTITUTE: Question = Question {
    title: "Substitute",
    file: "queries/6-substitute.cypher",
    cypher: include_str!("../queries/6-substitute.cypher"),
};
/// Question 7: one bought lot, forward to its trip, its meals and its leftovers at any depth.
pub const ONE_PURCHASE: Question = Question {
    title: "One purchase, start to finish",
    file: "queries/7-one-purchase.cypher",
    cypher: include_str!("../queries/7-one-purchase.cypher"),
};
