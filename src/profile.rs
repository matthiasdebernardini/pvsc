//! The profile: answers to the video's eight self-assessment questions, plus
//! meals per day and the store tier. It is one `Person` node, and it turns
//! into the trade-off weights the planner uses. No profile is perfect: each
//! answer moves weight from one goal to another.

use serde_json::{Value as Json, json};

use crate::error::{Error, Result};
use crate::store::Store;

/// The one person this kitchen plans for.
pub const PERSON: &str = "me";

/// The diets a profile can name, widest first.
pub const DIETS: &[&str] = &["omnivore", "pescatarian", "vegetarian", "vegan"];
/// The answers to the variety, waste and energy questions.
pub const LEVELS: &[&str] = &["low", "medium", "high"];
/// The store tiers: the low-cost store or the premium one.
pub const TIERS: &[&str] = &["low-cost", "premium"];
/// The days of the week, Monday first, as the profile writes them.
pub const DAYS: &[&str] = &["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// The person's answers to the setup questions.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Profile {
    /// 1. Who and how many people are you shopping for? (people eating each meal)
    pub household: i64,
    /// 2. What is your preferred diet?
    pub diet: String,
    /// 3. What budget do you like to spend? (US dollars a week)
    pub budget: f64,
    /// 4. When and where do you have time to grocery shop? (weekdays)
    pub shop_days: Vec<String>,
    /// 5. When do you have time to cook, and when not? (minutes on a normal
    ///    day, and the weekdays with no time to cook)
    pub cook_minutes: i64,
    pub busy_days: Vec<String>,
    /// 6. How important is variety from week to week?
    pub variety: String,
    /// 7. How sensitive are you to food waste?
    pub waste: String,
    /// 8. How much mental energy do you want to spend on food?
    pub energy: String,
    /// Meals cooked or eaten a day, 1 to 3.
    pub meals_per_day: i64,
    /// Which store to shop by default: low-cost (Kroger) or premium (Whole Foods).
    pub tier: String,
}

impl Default for Profile {
    /// The video's defaults: two trips a week, 20-minute meals, low effort,
    /// the low-cost store.
    fn default() -> Self {
        Profile {
            household: 1,
            diet: "omnivore".into(),
            budget: 75.0,
            shop_days: vec!["tue".into(), "sat".into()],
            cook_minutes: 20,
            busy_days: vec![],
            variety: "medium".into(),
            waste: "high".into(),
            energy: "low".into(),
            meals_per_day: 2,
            tier: "low-cost".into(),
        }
    }
}

/// The answers to change; `None` keeps the current answer.
#[derive(Debug, Clone, Default)]
// An options struct the CLI (main.rs, its own crate) builds with a struct
// literal, which #[non_exhaustive] forbids from another crate.
// ast-grep-ignore: non-exhaustive-pub-struct
pub struct Answers<'input> {
    pub household: Option<i64>,
    pub diet: Option<&'input str>,
    pub budget: Option<f64>,
    pub shop_days: Option<&'input str>,
    pub cook_minutes: Option<i64>,
    pub busy_days: Option<&'input str>,
    pub variety: Option<&'input str>,
    pub waste: Option<&'input str>,
    pub energy: Option<&'input str>,
    pub meals_per_day: Option<i64>,
    pub tier: Option<&'input str>,
}

/// What the planner reads from a profile.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Weights {
    /// Trade-off weights, each 0 to 1, summing to 1.
    pub cost: f64,
    pub time: f64,
    pub variety: f64,
    pub waste: f64,
    pub quality: f64,
    /// Longest an everyday meal may take.
    pub max_minutes: i64,
    /// How many recent meals' sauces `suggest` will not repeat.
    pub sauce_window: i64,
    /// How many recent meals' carbs `suggest` will not repeat.
    pub carb_window: i64,
    /// Servings each meal takes from a lot.
    pub servings: f64,
    /// The store new lots and lists default to.
    pub store: String,
    /// Ingredient `animal` kinds the diet leaves out.
    pub excluded: Vec<String>,
}

fn level(value: &str) -> f64 {
    match value {
        "low" => 0.2,
        "medium" => 0.5,
        _ => 1.0,
    }
}

impl Profile {
    /// What the planner reads from these answers.
    pub fn weights(&self) -> Weights {
        let per_meal = self.budget / (self.household * self.meals_per_day * 7) as f64;
        let premium = self.tier == "premium";
        let cost = match per_meal {
            p if p < 3.0 => 1.0,
            p if p < 6.0 => 0.6,
            _ => 0.3,
        } * if premium { 0.5 } else { 1.0 };
        let minutes = match self.cook_minutes {
            m if m <= 20 => 1.0,
            m if m <= 40 => 0.6,
            _ => 0.3,
        };
        // Low mental energy wants quick, obvious meals: it weighs like time.
        let time = (minutes + (1.2 - level(&self.energy))) / 2.0;
        let variety = level(&self.variety);
        let waste = level(&self.waste);
        let quality = if premium { 1.0 } else { 0.3 };
        let total = cost + time + variety + waste + quality;
        let round = |x: f64| (x / total * 1000.0).round() / 1000.0;
        Weights {
            cost: round(cost),
            time: round(time),
            variety: round(variety),
            waste: round(waste),
            quality: round(quality),
            max_minutes: self.cook_minutes,
            sauce_window: match self.variety.as_str() {
                "low" => 1,
                "medium" => 2,
                _ => 3,
            },
            carb_window: if self.variety == "high" { 2 } else { 1 },
            servings: self.household as f64,
            store: if premium { "Whole Foods" } else { "Kroger" }.into(),
            excluded: match self.diet.as_str() {
                "pescatarian" => vec!["meat"],
                "vegetarian" => vec!["meat", "fish"],
                "vegan" => vec!["meat", "fish", "egg", "dairy"],
                _ => vec![],
            }
            .into_iter()
            .map(str::to_string)
            .collect(),
        }
    }

    /// The answers as JSON, as saved on the `Person` node.
    pub fn to_json(&self) -> Json {
        json!({
            "household": self.household, "diet": self.diet, "budget": self.budget,
            "shop_days": self.shop_days, "cook_minutes": self.cook_minutes, "busy_days": self.busy_days,
            "variety": self.variety, "waste": self.waste, "energy": self.energy,
            "meals_per_day": self.meals_per_day, "tier": self.tier,
        })
    }

    fn apply(&mut self, a: &Answers) -> Result<()> {
        let one_of = |field: &str, value: &str, allowed: &[&str]| -> Result<String> {
            if allowed.contains(&value) {
                Ok(value.to_string())
            } else {
                Err(Error::invalid(
                    format!("{field} {value:?} is not one of {allowed:?}"),
                    format!("Pass --{field} as one of: {}.", allowed.join(", ")),
                ))
            }
        };
        let days = |field: &str, value: &str| -> Result<Vec<String>> {
            value
                .split(',')
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .map(|d| one_of(field, &d.to_lowercase(), DAYS))
                .collect()
        };
        let range = |field: &str, value: i64, low: i64, high: i64| -> Result<i64> {
            if (low..=high).contains(&value) {
                Ok(value)
            } else {
                Err(Error::invalid(
                    format!("{field} {value} is outside {low} to {high}"),
                    format!("Pass --{field} from {low} to {high}."),
                ))
            }
        };
        if let Some(v) = a.household {
            self.household = range("household", v, 1, 12)?;
        }
        if let Some(v) = a.diet {
            self.diet = one_of("diet", v, DIETS)?;
        }
        if let Some(v) = a.budget {
            if !(v > 0.0 && v.is_finite()) {
                return Err(Error::invalid(
                    format!("budget {v} must be above zero"),
                    "Pass --budget in US dollars a week.",
                ));
            }
            self.budget = v;
        }
        if let Some(v) = a.shop_days {
            self.shop_days = days("shop-days", v)?;
        }
        if let Some(v) = a.cook_minutes {
            self.cook_minutes = range("cook-minutes", v, 5, 240)?;
        }
        if let Some(v) = a.busy_days {
            self.busy_days = days("busy-days", v)?;
        }
        if let Some(v) = a.variety {
            self.variety = one_of("variety", v, LEVELS)?;
        }
        if let Some(v) = a.waste {
            self.waste = one_of("waste", v, LEVELS)?;
        }
        if let Some(v) = a.energy {
            self.energy = one_of("energy", v, LEVELS)?;
        }
        if let Some(v) = a.meals_per_day {
            self.meals_per_day = range("meals", v, 1, 3)?;
        }
        if let Some(v) = a.tier {
            self.tier = one_of("tier", v, TIERS)?;
        }
        Ok(())
    }
}

/// The saved profile, or the defaults when none is saved. The flag says which.
pub fn get(store: &mut Store) -> Result<(Profile, bool)> {
    // A rating or a dislike makes the Person too; only `set` gives it answers.
    let rows = store.rows(
        "MATCH (p:Person {name: $name}) WHERE p.diet IS NOT NULL RETURN p {.*} AS p",
        json!({"name": PERSON}),
    )?;
    let Some(row) = rows.into_iter().next() else {
        return Ok((Profile::default(), false));
    };
    let p = &row["p"];
    let d = Profile::default();
    let text = |k: &str, default: &str| p[k].as_str().unwrap_or(default).to_string();
    let list = |k: &str, default: &[String]| {
        p[k].as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_else(|| default.to_vec())
    };
    Ok((
        Profile {
            household: p["household"].as_i64().unwrap_or(d.household),
            diet: text("diet", &d.diet),
            budget: p["budget"].as_f64().unwrap_or(d.budget),
            shop_days: list("shop_days", &d.shop_days),
            cook_minutes: p["cook_minutes"].as_i64().unwrap_or(d.cook_minutes),
            busy_days: list("busy_days", &d.busy_days),
            variety: text("variety", &d.variety),
            waste: text("waste", &d.waste),
            energy: text("energy", &d.energy),
            meals_per_day: p["meals_per_day"].as_i64().unwrap_or(d.meals_per_day),
            tier: text("tier", &d.tier),
        },
        true,
    ))
}

/// Change some answers and save the profile.
pub fn set(store: &mut Store, answers: &Answers) -> Result<Profile> {
    let (mut profile, _) = get(store)?;
    profile.apply(answers)?;
    store.run(
        "MERGE (p:Person {name: $name}) SET p += $props",
        json!({"name": PERSON, "props": profile.to_json()}),
    )?;
    Ok(profile)
}

/// The weights of the saved profile (or the defaults).
pub fn weights(store: &mut Store) -> Result<Weights> {
    Ok(get(store)?.0.weights())
}

/// The weights as JSON, as the profile commands answer them.
pub fn weights_json(w: &Weights) -> Json {
    json!({
        "trade_offs": {"cost": w.cost, "time": w.time, "variety": w.variety, "waste": w.waste, "quality": w.quality},
        "max_minutes": w.max_minutes, "sauce_window": w.sauce_window, "carb_window": w.carb_window,
        "servings": w.servings, "store": w.store, "excluded": w.excluded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_profile_means_the_defaults() {
        let mut store = Store::open(":memory:").unwrap();
        let (profile, saved) = get(&mut store).unwrap();
        assert!(!saved);
        assert_eq!(profile, Profile::default());
        assert_eq!(profile.weights().store, "Kroger");
        assert_eq!(profile.weights().max_minutes, 20);
    }

    #[test]
    fn set_saves_answers_on_the_person_node_and_keeps_the_rest() {
        let mut store = Store::open(":memory:").unwrap();
        set(
            &mut store,
            &Answers {
                household: Some(2),
                diet: Some("vegetarian"),
                shop_days: Some("Mon, thu"),
                ..Default::default()
            },
        )
        .unwrap();
        set(
            &mut store,
            &Answers {
                tier: Some("premium"),
                ..Default::default()
            },
        )
        .unwrap();
        let (profile, saved) = get(&mut store).unwrap();
        assert!(saved);
        assert_eq!(profile.household, 2);
        assert_eq!(profile.diet, "vegetarian");
        assert_eq!(profile.shop_days, ["mon", "thu"]);
        assert_eq!(profile.tier, "premium");
        let count = store
            .scalar("MATCH (p:Person) RETURN count(p)", Json::Null)
            .unwrap();
        assert_eq!(count, json!(1));
    }

    #[test]
    fn bad_answers_are_refused_with_the_choices() {
        let mut store = Store::open(":memory:").unwrap();
        let err = set(
            &mut store,
            &Answers {
                meals_per_day: Some(4),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.fix().contains("1 to 3"), "{}", err.fix());
        let err = set(
            &mut store,
            &Answers {
                diet: Some("keto"),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.fix().contains("vegan"), "{}", err.fix());
        let err = set(
            &mut store,
            &Answers {
                shop_days: Some("someday"),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT");
    }

    #[test]
    fn answers_move_the_trade_offs() {
        let base = Profile::default().weights();
        let sum = base.cost + base.time + base.variety + base.waste + base.quality;
        assert!((sum - 1.0).abs() < 0.01, "{sum}");

        let picky = Profile {
            variety: "high".into(),
            ..Profile::default()
        }
        .weights();
        assert!(picky.variety > base.variety);
        assert_eq!((picky.sauce_window, picky.carb_window), (3, 2));

        let premium = Profile {
            tier: "premium".into(),
            ..Profile::default()
        }
        .weights();
        assert!(premium.quality > base.quality && premium.cost < base.cost);
        assert_eq!(premium.store, "Whole Foods");

        let relaxed = Profile {
            cook_minutes: 60,
            energy: "high".into(),
            ..Profile::default()
        }
        .weights();
        assert!(relaxed.time < base.time);
        assert_eq!(relaxed.max_minutes, 60);

        let vegan = Profile {
            diet: "vegan".into(),
            household: 3,
            ..Profile::default()
        }
        .weights();
        assert_eq!(vegan.excluded, ["meat", "fish", "egg", "dairy"]);
        assert_eq!(vegan.servings, 3.0);
    }
}
