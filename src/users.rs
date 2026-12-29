//! Users of a dumBot server, and who can use each bot. One user is the root (the server's
//! owner): it can use every bot, manages users, and controls the server's global settings and
//! variables. Other users own the bots they make, and can be given access to someone else's
//! bot (sharing). Kept in `~/.local/share/dumbot/users.json` and `access.json`, owner-only.
//!
//! Which user a paired app belongs to is recorded on its entry in `server-clients.json` (see
//! `remote::Clients`). A computer running its own bots has no users: it acts as root.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::bots;
use crate::remote::write_private;
use crate::store;

/// The root user's id.
pub const ROOT: &str = "root";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub name: String,
    /// The server's owner.
    #[serde(default)]
    pub root: bool,
    #[serde(default)]
    pub created: i64,
}

/// Who a request acts as: the user a paired app belongs to, or the local computer's owner.
#[derive(Debug, Clone, PartialEq)]
pub struct Actor {
    pub id: String,
    pub root: bool,
}

impl Actor {
    pub fn root() -> Actor {
        Actor {
            id: ROOT.into(),
            root: true,
        }
    }

    pub fn of(user: &User) -> Actor {
        Actor {
            id: user.id.clone(),
            root: user.root,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Users {
    #[serde(default)]
    pub users: Vec<User>,
}

fn users_path() -> PathBuf {
    store::data_dir().join("users.json")
}

impl Users {
    /// Every user, with root made first if there is none yet (existing servers have only root).
    pub fn load() -> Users {
        let mut u: Users = std::fs::read(users_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if !u.users.iter().any(|x| x.id == ROOT) {
            u.users.insert(
                0,
                User {
                    id: ROOT.into(),
                    name: ROOT.into(),
                    root: true,
                    created: bots::now(),
                },
            );
        }
        u
    }

    pub fn save(&self) -> Result<()> {
        write_private(&users_path(), &serde_json::to_vec_pretty(self)?)
    }

    pub fn get(&self, id: &str) -> Option<&User> {
        self.users.iter().find(|u| u.id == id)
    }

    /// Finds a user by id or by name (ignoring case).
    pub fn find(&self, name_or_id: &str) -> Option<&User> {
        let q = name_or_id.trim();
        self.users
            .iter()
            .find(|u| u.id == q)
            .or_else(|| self.users.iter().find(|u| u.name.eq_ignore_ascii_case(q)))
    }

    pub fn add(&mut self, name: &str) -> Result<User> {
        let name = name.trim();
        if name.is_empty() {
            return Err(anyhow!("give the user a name"));
        }
        if name.chars().count() > 80 {
            return Err(anyhow!("a user's name is shorter than 80 characters"));
        }
        if self.find(name).is_some() {
            return Err(anyhow!("there is already a user called {name}"));
        }
        let id = bots::slugify(name);
        if id.is_empty() || id == ROOT || self.get(&id).is_some() {
            return Err(anyhow!("{name:?} can't be a user's name"));
        }
        let user = User {
            id,
            name: name.into(),
            root: false,
            created: bots::now(),
        };
        self.users.push(user.clone());
        self.save()?;
        Ok(user)
    }

    pub fn remove(&mut self, id: &str) -> Result<User> {
        if id == ROOT {
            return Err(anyhow!("the root user can't be removed"));
        }
        let i = self
            .users
            .iter()
            .position(|u| u.id == id)
            .ok_or_else(|| anyhow!("no user {id:?}"))?;
        let user = self.users.remove(i);
        self.save()?;
        Ok(user)
    }
}

/// Who owns a bot and the other users it's shared with.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BotAccess {
    /// The owner's user id; empty means root.
    #[serde(default)]
    pub owner: String,
    /// Other users who can use the bot.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub shared: BTreeSet<String>,
}

impl BotAccess {
    pub fn owner(&self) -> &str {
        if self.owner.is_empty() {
            ROOT
        } else {
            &self.owner
        }
    }
}

/// Every bot's owner and sharing, by slug. Bots with no entry belong to root.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Access {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bots: BTreeMap<String, BotAccess>,
}

fn access_path() -> PathBuf {
    store::data_dir().join("access.json")
}

impl Access {
    pub fn load() -> Access {
        std::fs::read(access_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        write_private(&access_path(), &serde_json::to_vec_pretty(self)?)
    }

    /// The bot's entry, with root filled in as the owner when unset.
    pub fn of(&self, slug: &str) -> BotAccess {
        let mut a = self.bots.get(slug).cloned().unwrap_or_default();
        if a.owner.is_empty() {
            a.owner = ROOT.into();
        }
        a
    }

    /// Whether `actor` can see and use the bot: root, its owner, or someone it's shared with.
    pub fn can_use(&self, actor: &Actor, slug: &str) -> bool {
        if actor.root {
            return true;
        }
        self.bots
            .get(slug)
            .is_some_and(|a| a.owner() == actor.id || a.shared.contains(&actor.id))
    }

    /// Whether `actor` owns the bot (or is root): can delete it and change who it's shared with.
    pub fn can_manage(&self, actor: &Actor, slug: &str) -> bool {
        actor.root || self.bots.get(slug).is_some_and(|a| a.owner() == actor.id)
    }

    pub fn set_owner(&mut self, slug: &str, owner: &str) {
        self.bots.entry(slug.into()).or_default().owner = owner.into();
    }

    pub fn set_shared(&mut self, slug: &str, users: BTreeSet<String>) {
        let entry = self.bots.entry(slug.into()).or_default();
        entry.shared = users;
        if entry.owner.is_empty() && entry.shared.is_empty() {
            self.bots.remove(slug);
        }
    }

    pub fn remove(&mut self, slug: &str) {
        self.bots.remove(slug);
    }

    /// Moves a user's bots to `to` and stops sharing any bot with them.
    pub fn reassign(&mut self, from: &str, to: &str) {
        for a in self.bots.values_mut() {
            if a.owner() == from {
                a.owner = to.into();
            }
            a.shared.remove(from);
        }
        self.bots
            .retain(|_, a| !(a.owner.is_empty() && a.shared.is_empty()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_defaults_to_root_and_shares() {
        let mut a = Access::default();
        a.bots.insert(
            "alices".into(),
            BotAccess {
                owner: "alice".into(),
                shared: BTreeSet::from(["bob".into()]),
            },
        );
        let root = Actor::root();
        let alice = Actor {
            id: "alice".into(),
            root: false,
        };
        let bob = Actor {
            id: "bob".into(),
            root: false,
        };
        let carol = Actor {
            id: "carol".into(),
            root: false,
        };
        assert!(a.can_use(&root, "legacy") && a.can_manage(&root, "legacy"));
        assert!(!a.can_use(&alice, "legacy"));
        assert!(a.can_use(&alice, "alices") && a.can_manage(&alice, "alices"));
        assert!(a.can_use(&bob, "alices") && !a.can_manage(&bob, "alices"));
        assert!(!a.can_use(&carol, "alices"));
        a.reassign("alice", ROOT);
        assert_eq!(a.of("alices").owner(), ROOT);
        assert!(!a.can_use(&alice, "alices"));
        assert!(a.can_use(&bob, "alices"));
    }
}
