//! Explicit style choices are ordered independently of sort and column saves (fork issue #1).
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub volume: String,
    pub path: String,
}

impl Target {
    pub fn new(volume: String, relative: &str) -> Option<Self> {
        if volume.is_empty() { return None }
        let mut path = String::new();
        for part in relative.split(['/', '\\']) {
            match part {
                "" | "." => continue,
                ".." => return None,
                _ => {
                    path.push_str(&part.to_lowercase());
                    path.push('\\');
                }
            }
        }
        Some(Self { volume: volume.to_lowercase(), path })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Scope { Folder, Tree, Drive, All }

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub scope: Scope,
    pub target: Target,
    pub view: u8,
}

impl Rule {
    pub fn matches(&self, here: &Target) -> bool {
        match self.scope {
            Scope::All => true,
            Scope::Drive => self.target.volume == here.volume,
            Scope::Tree => self.target.volume == here.volume && here.path.starts_with(&self.target.path),
            Scope::Folder => self.target == *here,
        }
    }
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Rules(Vec<Rule>);

impl Rules {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let rules: Self = serde_json::from_slice(bytes).ok()?;
        if rules.0.len() > 4000 { return None }
        for rule in &rules.0 {
            let target = &rule.target;
            if rule.view > 5 { return None }
            match rule.scope {
                Scope::All if target.path.is_empty() && target.volume.is_empty() => (),
                Scope::Drive if target.path.is_empty() && !target.volume.is_empty() => (),
                Scope::Folder | Scope::Tree if Target::new(target.volume.clone(), &target.path)? == *target => (),
                _ => return None,
            }
        }
        Some(rules)
    }

    pub fn matching<'a>(&'a self, here: &'a Target) -> impl Iterator<Item = &'a Rule> {
        self.0.iter().rev().filter(move |r| r.matches(here))
    }

    pub fn remove(&mut self, rule: &Rule) {
        self.0.retain(|r| r != rule);
    }

    pub fn apply(&mut self, here: &Target, scope: Scope, view: u8) {
        let mut target = here.clone();
        if matches!(scope, Scope::Drive | Scope::All) { target.path.clear(); }
        if scope == Scope::All { target.volume.clear(); }
        self.0.retain(|r| r.scope != scope || r.target != target);
        if self.0.len() >= 4000 {
            let oldest = self.0.iter().position(|r| r.scope == Scope::Folder).unwrap_or(0);
            self.0.remove(oldest);
        }
        self.0.push(Rule { scope, target, view });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Scope::*;

    fn at(volume: &str, path: &str) -> Target {
        Target::new(volume.into(), path).unwrap()
    }

    #[test]
    fn every_style_and_scope_survives_restart() {
        for view in 0..=5 {
            for scope in [Folder, Tree, Drive, All] {
                let mut rules = Rules::default();
                let here = at("D", "Media");
                for _ in 0..2 { rules.apply(&here, scope, view); }
                let rules = Rules::decode(&serde_json::to_vec(&rules).unwrap()).unwrap();
                assert_eq!(rules.0.len(), 1);
                for (place, applies) in [
                    (at("d", r"MEDIA\.\\"), true),
                    (at("d", "media/future"), scope != Folder),
                    (at("d", "media2"), matches!(scope, Drive | All)),
                    (at("other", "media"), scope == All),
                ] {
                    assert_eq!(rules.matching(&place).next().map(|r| r.view), applies.then_some(view));
                }
            }
        }
    }

    #[test]
    fn later_choices_win_and_removal_reveals_previous_rules() {
        let mut rules = Rules::default();
        let one = at("D", "media/one");
        let parent = at("D", "media");
        let child = at("D", "media/new");
        let current = |r: &Rules, p: &Target| r.matching(p).next().map(|r| r.view);
        assert_eq!(current(&rules, &one), None);
        rules.apply(&one, All, 1);
        rules.apply(&one, Drive, 4);
        rules.apply(&parent, Tree, 3);
        rules.apply(&one, Folder, 0);
        assert_eq!(current(&rules, &one), Some(0));
        assert_eq!(current(&rules, &child), Some(3));
        assert_eq!(current(&rules, &at("D", "elsewhere")), Some(4));
        assert_eq!(current(&rules, &at("C", "media")), Some(1));
        rules.apply(&one, All, 1);
        assert_eq!(current(&rules, &one), Some(1));
        let global = rules.matching(&one).next().unwrap().clone();
        rules.remove(&global);
        assert_eq!(current(&rules, &one), Some(0));
        let tree = rules.matching(&one).find(|r| r.scope == Tree).unwrap().clone();
        rules.remove(&tree);
        assert_eq!(current(&rules, &child), Some(4));
    }

    #[test]
    fn volume_boundaries_and_invalid_inputs() {
        assert!(Target::new(String::new(), "x").is_none());
        assert!(Target::new("D".into(), "x/../y").is_none());
        assert!(Rules::decode(b"broken").is_none());
        assert!(Rules::decode(br#"[{"scope":"All","target":{"volume":"","path":""},"view":6}]"#).is_none());
        let mut rules = Rules::default();
        rules.apply(&at(r"\\nas\photos", ""), Tree, 5);
        assert!(rules.matching(&at(r"\\nas\photos2", "")).next().is_none());
        rules.apply(&at("old-guid", ""), Drive, 2);
        assert!(rules.matching(&at("new-guid", "a/".repeat(10000).as_str())).next().is_none());
    }
}
