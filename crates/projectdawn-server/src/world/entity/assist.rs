//! Creatures that help their own kind.
//!
//! The user, 2026-12-28: "Some mobs are social and help eachother, and others
//! dont. this will be a case-by-case basis. Undead and animals arent
//! typically social, but humanoids and intelligent creatures assist
//! eachother. This all happens within a particular range also."
//!
//! A creature has an `assist` range in its data (`MobTemplate::assist`), or
//! none, and one with none helps nobody. One that has a range, standing idle,
//! takes up the fight of another creature of its own faction when:
//!
//! - that creature is in a fight it can get on with (`Chase` or `Attack`,
//!   with a target, and not evading: below) and stands within the range;
//! - the helper sees that creature, or the body it is after (a wall between
//!   it and both, and it has noticed nothing);
//! - that body is one a mob may notice (alive, in the world, not hidden: the
//!   AI's own lists) and well inside the helper's OWN leash
//!   (`JOINS_WITHIN`). `tick_chase` drops a target past the leash at once,
//!   so one handed over from further out would set the helper off and send
//!   it home again in the same breath, and at the very edge it would do so
//!   with every step its target took.
//!
//! It takes that body as its target (`Entity::help_kin`) and from then on it
//! is a creature that noticed somebody. It gets there by its own feet; one
//! that cannot is held, evades and gives up by rule C5, and nothing of that
//! is touched here. One that has come to help is itself a fight others can
//! take up, so a camp that stands close together comes one after another and
//! a camp that is spread out does not.
//!
//! It must never be a way to get at a creature for free, to make one answer
//! to somebody for what they did not do, or to make the server work for
//! nothing. So:
//!
//! - Helping is noticing. A helper is in exactly the state of a creature
//!   whose own scan found that target: a target, and nothing on its hate
//!   list. Hate is what somebody did to it, and whoever a camp merely came
//!   for has done nothing. (A pack's join leaves a token of hate,
//!   `roam::PACK_JOIN_THREAT`. Here that would keep a passer-by on a
//!   creature's list after somebody else had drawn it off: hunted for as
//!   long as that one kept it busy, so refused every vehicle, and answering
//!   in standing for a kill they had no part in.) Nothing of what judges
//!   whether it can get there is written either, so a perch, a door or the
//!   water is no different for one that came to help.
//! - Only a fight that is getting somewhere is taken up. A creature that is
//!   held from its target and evades (rule C5) is in none: nobody runs to
//!   the foot of a rock because one of its kind stands there helpless. So a
//!   fight that cannot be won does not go round a camp, each one coming as
//!   the last gives up.
//! - Only an idle creature helps: not one walking home (it evades and heals
//!   first), not one asleep or stunned, not a pet.
//! - What it may cost is bounded: a creature weighs the nearest few fights of
//!   its kind (`FIGHTS_WEIGHED_MOST`); a tick measures only so many fights
//!   against the creatures that ask (`WEIGHED_A_TICK_MOST`) and asks only so
//!   many times whether one body sees another (`SIGHTS_A_TICK_MOST`),
//!   however many stand idle beside however many fights. Both are more than
//!   every creature the zone itself spawns could ask in one tick (a test
//!   holds the tables to it), so none of them ever waits. Only in a crowd a
//!   GM has spawned can a tick run out, and then those looked at last wait
//!   (anywhere in the zone), not for a tick but for as long as the crowd
//!   stands as it does: while those looked at before them stand idle beside
//!   fights they cannot see (the sights), or simply stand idle, wherever
//!   they are, while many of their faction fight (each one that asks is
//!   measured against every fight of its faction, before any distance).
//!
//! Wolf packs are not this: a pack helps its own pack, whatever stands
//! between them, from `roam::PACK_SOCIAL_RANGE` (`roam::pack_fight_to_join`).
//!
//! What it does not do:
//!
//! - It does not come from beyond its leash. All that help today have the
//!   35 m floor, so somebody who strikes from full spell reach (30 m) gets
//!   the one they struck and only those of its kind that stand no further
//!   from them than about 31 m. A careful pull still takes one from a camp.
//! - It does not help one that is on its way round something. A creature
//!   that walks along a wall, or to a doorway, toward somebody it will get
//!   to is held in rule C5's sense for the whole of that way (it evades
//!   after its second), and one that evades is no fight to its kind. One it
//!   passes on the way stands where it is; when it has come clear and
//!   struck, it is a fight again, and those within range of it there come.
//! - A creature whose own scan keeps finding somebody it cannot get to (they
//!   stand in its sight on a top) sets off after them again each time it has
//!   been home, as it always did. Each time it sets off, before it is held,
//!   it is a fight its neighbours take up.
//! - It weighs the nearest few fights. With more than that many of its kind
//!   fighting within its range, the nearest all out of its sight and one
//!   further off in the open, it has noticed nothing.
//! - It asks whether it sees them as the doors stand: through an open door,
//!   yes; through a shut one, no.
//!
//! Not built, and not asked for: a creature that runs for help, one that
//! calls its kind from further off than it stands, help between factions
//! that are allies.

use super::{target_pos, EnemyState, Entity};
use crate::world::connection::Vec3f;
use crate::world::terrain::Terrain;
use protocol::world::EntityId;
use std::collections::HashMap;
use std::time::Instant;

/// The share of its leash a body must be inside for a creature to take up a
/// fight against it. Short of the whole, so that a body at the leash's edge
/// does not set the creature off and send it home with every step.
pub const JOINS_WITHIN: f32 = 0.9;
/// How many fights of its kind one creature weighs in a tick, nearest first.
/// More than that stand within one creature's range only when a whole camp
/// is on one body, and then the nearest say what the rest would.
pub const FIGHTS_WEIGHED_MOST: usize = 4;
/// How many times a tick asks, on this rule's account, whether one body sees
/// another. A creature asks two a fight it weighs at the most (eight in
/// all), so this is sixteen creatures that see nothing and many more that do,
/// and more than every creature the zone spawns that helps at all could ask
/// at once.
pub const SIGHTS_A_TICK_MOST: usize = 128;
/// The most one creature asks in one tick: whether it sees the one in the
/// fight, and whether it sees the one that fight is with, for each fight it
/// weighs. (What the tests hold the rule and the zone's tables to.)
#[cfg(test)]
pub const SIGHTS_A_CREATURE_MOST: usize = 2 * FIGHTS_WEIGHED_MOST;
/// How many fights a tick measures against the creatures that ask (one for
/// every fight of its faction, for each creature that asks). The zone's own
/// creatures come to a few dozen.
pub const WEIGHED_A_TICK_MOST: usize = 4096;

/// One creature in a fight a helper might take up: who it is, where it
/// stands, whom it is after and where they are.
#[derive(Debug, Clone, Copy)]
pub struct Fight {
    pub fighter: EntityId,
    pub at: Vec3f,
    pub target: EntityId,
    pub target_at: Vec3f,
}

/// The fights of one tick that might be taken up, by the faction of the
/// creature in each, and what the tick has left to ask about them.
#[derive(Debug)]
pub struct Fights {
    by_faction: HashMap<String, Vec<Fight>>,
    sights_left: usize,
    weighed_left: usize,
}

impl Fights {
    /// The fights going on among `creatures` as the tick begins that one of
    /// their kind might take up: every creature of a faction, nobody's pet,
    /// that is after somebody a mob may notice and is not held from them.
    /// `targets` are the bodies a mob may fight (the AI's list: living
    /// players and pets); `hidden` are those a mob's own scan passes over
    /// (Hide, feign death, somebody nothing can touch).
    ///
    /// (A charmed creature is its charmer's and in no fight of its kind's. A
    /// creature on its way home is in none either, and neither is a dead
    /// one: both are in other states.)
    pub fn of<'a>(
        creatures: impl Iterator<Item = &'a Entity>,
        targets: &[(EntityId, Vec3f)],
        hidden: &[EntityId],
        now: Instant,
    ) -> Self {
        let mut by_faction: HashMap<String, Vec<Fight>> = HashMap::new();
        for e in creatures {
            if e.owner.is_some()
                || !matches!(e.state, EnemyState::Chase | EnemyState::Attack)
                || e.is_evading(now)
            {
                continue;
            }
            let (Some(target), Some(faction)) = (e.target, e.mob.faction.as_deref()) else {
                continue;
            };
            if hidden.contains(&target) {
                continue;
            }
            let Some(target_at) = target_pos(targets, target) else {
                continue;
            };
            let fight = Fight {
                fighter: e.id,
                at: e.pos,
                target,
                target_at,
            };
            match by_faction.get_mut(faction) {
                Some(fights) => fights.push(fight),
                None => {
                    by_faction.insert(faction.to_string(), vec![fight]);
                }
            }
        }
        Self {
            by_faction,
            sights_left: SIGHTS_A_TICK_MOST,
            weighed_left: WEIGHED_A_TICK_MOST,
        }
    }

    /// Whether nothing is in a fight (so nobody has anything to take up).
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.by_faction.is_empty()
    }

    /// How many sights this tick has asked for.
    #[cfg(test)]
    pub fn sights_asked(&self) -> usize {
        SIGHTS_A_TICK_MOST - self.sights_left
    }

    /// How many fights this tick has measured against creatures that asked.
    #[cfg(test)]
    pub fn weighed(&self) -> usize {
        WEIGHED_A_TICK_MOST - self.weighed_left
    }

    /// The target `me` takes from a fight of its own kind, if it takes one up
    /// this tick (the module's rule).
    pub fn fight_to_join(&mut self, me: &Entity, terrain: &Terrain) -> Option<EntityId> {
        let range = me.mob.assist?;
        // (Idle is alive, and in no fight of its own: it is in no list here.)
        if me.state != EnemyState::Idle || me.owner.is_some() || me.is_mezzed() || me.is_stunned() {
            return None;
        }
        if self.sights_left == 0 {
            return None;
        }
        let fights = self.by_faction.get(me.mob.faction.as_deref()?)?;
        self.weighed_left = self.weighed_left.checked_sub(fights.len())?;
        let reach = me.leash_range() * JOINS_WITHIN;
        // The nearest few it might take up: (how far off the one in it is,
        // the fight). Nearest first, and between two as near, the lower id:
        // the same answer whatever order the creatures were looked at in.
        let mut near: [Option<(f32, Fight)>; FIGHTS_WEIGHED_MOST] = [None; FIGHTS_WEIGHED_MOST];
        for fight in fights {
            let off = me.pos.distance_to(fight.at);
            if !(off <= range) || !(me.pos.distance_to(fight.target_at) <= reach) {
                continue;
            }
            let mut held = (off, *fight);
            for slot in &mut near {
                match slot {
                    Some(kept) => {
                        let before = held.0 < kept.0
                            || (held.0 == kept.0 && held.1.fighter < kept.1.fighter);
                        if before {
                            std::mem::swap(kept, &mut held);
                        }
                    }
                    None => {
                        *slot = Some(held);
                        break;
                    }
                }
            }
        }
        // Whether it sees a target is asked once, whichever fights are with
        // them: these are the ones it has asked after and does not see.
        let mut unseen: [Option<EntityId>; FIGHTS_WEIGHED_MOST] = [None; FIGHTS_WEIGHED_MOST];
        for (_, fight) in near.into_iter().flatten() {
            if self.sees(terrain, me.pos, fight.at)? {
                return Some(fight.target);
            }
            if unseen.contains(&Some(fight.target)) {
                continue;
            }
            if self.sees(terrain, me.pos, fight.target_at)? {
                return Some(fight.target);
            }
            if let Some(slot) = unseen.iter_mut().find(|slot| slot.is_none()) {
                *slot = Some(fight.target);
            }
        }
        None
    }

    /// Whether a body at `from` sees one at `to`; `None` when the tick has
    /// asked all it may, and whoever asked asks again next tick.
    fn sees(&mut self, terrain: &Terrain, from: Vec3f, to: Vec3f) -> Option<bool> {
        self.sights_left = self.sights_left.checked_sub(1)?;
        Some(terrain.can_see(from, to))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::entity::{ActiveCc, CcKind};
    use crate::world::obstacles::{Obstacles, Prism};
    use crate::world::roam;
    use crate::world::roam_map::RoamMap;
    use crate::world::zones::MobTemplate;
    use std::sync::Arc;
    use std::time::Duration;

    const GNOLLS: &str = "gnoll_raiders";
    /// The player the fights below are about.
    const PLAYER: EntityId = 7;
    const TICK: Duration = Duration::from_millis(50);

    fn at(x: f32, z: f32) -> Vec3f {
        Vec3f { x, y: 0.0, z }
    }

    /// A creature that aggros at 14 m, so its leash is the 35 m floor.
    fn template(faction: Option<&str>, assist: Option<f32>) -> MobTemplate {
        MobTemplate {
            name: "Test Gnoll".into(),
            level: 3,
            hp: 36.0,
            dmg: 7,
            xp: 0,
            speed: 3.0,
            aggro: 14.0,
            leash: None,
            melee_range: None,
            attack_interval: None,
            named_id: None,
            faction: faction.map(str::to_string),
            alignment: None,
            faction_hit: None,
            opens_doors: None,
            assist,
        }
    }

    fn open() -> Terrain {
        Terrain::flat(40, 5.0, 0.0)
    }

    fn with(prisms: &[Prism]) -> Terrain {
        open().with_obstacles(Arc::new(
            Obstacles::from_prisms(prisms).expect("good prisms"),
        ))
    }

    /// The open ground with a wall 6 m high along z, from `z0` to `z1`, at
    /// `x` (0.4 m thick).
    fn walled(x: f32, z0: f32, z1: f32) -> Terrain {
        with(&[Prism::rect(x - 0.2, z0, x + 0.2, z1, 0.0, 6.0)])
    }

    /// A gnoll that helps from 15 m, idle at `pos`.
    fn helper(id: u64, pos: Vec3f) -> Entity {
        let mut e = Entity::from_spawn(0, pos, template(Some(GNOLLS), Some(15.0)), Instant::now());
        e.id = id;
        e
    }

    /// A gnoll at `pos` in a fight with `target`.
    fn fighter(id: u64, pos: Vec3f, target: EntityId) -> Entity {
        let mut e = Entity::from_spawn(0, pos, template(Some(GNOLLS), None), Instant::now());
        e.id = id;
        e.target = Some(target);
        e.transition(EnemyState::Chase, Instant::now());
        e
    }

    /// The tick's fights among `others`, with the player at `player`.
    fn fights(others: &[&Entity], player: Vec3f) -> Fights {
        Fights::of(
            others.iter().copied(),
            &[(PLAYER, player)],
            &[],
            Instant::now(),
        )
    }

    /// What `me` takes up with `others` as the tick's creatures and the
    /// player at `player`.
    fn joins(me: &Entity, others: &[&Entity], player: Vec3f, terrain: &Terrain) -> Option<u64> {
        fights(others, player).fight_to_join(me, terrain)
    }

    #[test]
    fn a_creature_helps_its_own_kind_within_its_range() {
        let ground = open();
        let fight = fighter(1, at(0.0, 0.0), PLAYER);
        let player = at(0.0, 2.0);
        // 14.9 m from the fight: it comes. 15.1 m: it has noticed nothing.
        assert_eq!(
            joins(&helper(2, at(14.9, 0.0)), &[&fight], player, &ground),
            Some(PLAYER)
        );
        assert_eq!(
            joins(&helper(2, at(15.1, 0.0)), &[&fight], player, &ground),
            None
        );
        // The range is its own, creature by creature: one that helps from
        // 25 m comes from 20.
        let mut keen = helper(3, at(20.0, 0.0));
        keen.mob.assist = Some(25.0);
        assert_eq!(joins(&keen, &[&fight], player, &ground), Some(PLAYER));
    }

    #[test]
    fn one_with_no_range_helps_nobody_and_another_kind_is_not_its_own() {
        let ground = open();
        let fight = fighter(1, at(0.0, 0.0), PLAYER);
        let player = at(0.0, 2.0);
        // An animal, or one of the dead: no range in its data.
        let mut aloof = helper(2, at(3.0, 0.0));
        aloof.mob.assist = None;
        assert_eq!(joins(&aloof, &[&fight], player, &ground), None);
        // A bandit beside a gnoll's fight, and a gnoll beside a bandit's.
        let mut bandit = helper(3, at(3.0, 0.0));
        bandit.mob.faction = Some("bandits".into());
        assert_eq!(joins(&bandit, &[&fight], player, &ground), None);
        let mut bandits_fight = fighter(4, at(0.0, 0.0), PLAYER);
        bandits_fight.mob.faction = Some("bandits".into());
        assert_eq!(
            joins(&helper(2, at(3.0, 0.0)), &[&bandits_fight], player, &ground),
            None
        );
        assert_eq!(
            joins(&bandit, &[&bandits_fight], player, &ground),
            Some(PLAYER)
        );
        // One of no faction has no kind, whatever its data says.
        let mut nobody = helper(5, at(3.0, 0.0));
        nobody.mob.faction = None;
        assert_eq!(joins(&nobody, &[&fight], player, &ground), None);
        // And a fight is helped whether or not the one in it helps anybody:
        // the fighter above has no range of its own.
        assert_eq!(fight.mob.assist, None);
        assert_eq!(
            joins(&helper(2, at(3.0, 0.0)), &[&fight], player, &ground),
            Some(PLAYER)
        );
    }

    #[test]
    fn it_must_see_the_one_in_the_fight_or_the_one_it_is_after() {
        // The helper stands west of a wall at x = 0.
        let me = helper(2, at(-4.0, 0.0));
        // The fight and the player both behind the wall: nothing noticed.
        let ground = walled(0.0, -30.0, 30.0);
        let hid = fighter(1, at(4.0, 0.0), PLAYER);
        assert_eq!(joins(&me, &[&hid], at(4.0, 2.0), &ground), None);
        // The wall ends at z = 1: the fighter is behind it, the player is in
        // the open past its end. It sees whom the fight is with.
        let ground = walled(0.0, -30.0, 1.0);
        assert!(!ground.can_see(me.pos, hid.pos) && ground.can_see(me.pos, at(4.0, 8.0)));
        assert_eq!(joins(&me, &[&hid], at(4.0, 8.0), &ground), Some(PLAYER));
        // The other way round: its kind fights in the open, at somebody
        // behind the wall's end.
        let seen = fighter(1, at(4.0, 8.0), PLAYER);
        assert!(ground.can_see(me.pos, seen.pos) && !ground.can_see(me.pos, at(4.0, 0.0)));
        assert_eq!(joins(&me, &[&seen], at(4.0, 0.0), &ground), Some(PLAYER));
        // With no wall at all it is the plain case.
        assert_eq!(joins(&me, &[&hid], at(4.0, 2.0), &open()), Some(PLAYER));
    }

    /// It sees them as the doors stand: a house wall with a door in it
    /// between the helper and the fight. Shut, it has noticed nothing; open,
    /// it takes the fight up.
    #[test]
    fn through_an_open_door_it_sees_the_fight_and_through_a_shut_one_it_does_not() {
        let ground = with(&[
            Prism::rect(-0.2, -30.0, 0.2, -0.6, 0.0, 6.0),
            Prism::door(-0.15, -0.6, 0.15, 0.6, 0.0, 2.3),
            Prism::rect(-0.2, 0.6, 0.2, 30.0, 0.0, 6.0),
            // The lintel: the wall goes on over the door.
            Prism::rect(-0.2, -0.6, 0.2, 0.6, 2.3, 6.0),
        ]);
        let me = helper(2, at(-4.0, 0.0));
        let fight = fighter(1, at(4.0, 0.0), PLAYER);
        let player = at(5.5, 0.0);
        assert_eq!(joins(&me, &[&fight], player, &ground), None);
        assert!(ground.obstacles().set_open(0, true), "the door opens");
        assert_eq!(joins(&me, &[&fight], player, &ground), Some(PLAYER));
        assert!(ground.obstacles().set_open(0, false), "and shuts");
        assert_eq!(joins(&me, &[&fight], player, &ground), None);
    }

    #[test]
    fn the_one_it_is_after_must_be_noticeable_and_well_inside_its_leash() {
        let ground = open();
        let me = helper(2, at(0.0, 0.0));
        let leash = me.leash_range();
        assert_eq!(leash, 35.0, "the floor every creature that helps has today");
        let fight = fighter(1, at(5.0, 0.0), PLAYER);
        // Nine tenths of its leash (31.5 m) is as far as it sets out for: at
        // 33 m, well short of the 35 m it would chase to, it does not.
        assert_eq!(joins(&me, &[&fight], at(31.0, 0.0), &ground), Some(PLAYER));
        assert_eq!(joins(&me, &[&fight], at(32.0, 0.0), &ground), None);
        assert_eq!(joins(&me, &[&fight], at(33.0, 0.0), &ground), None);
        // It is the helper's own leash that is asked: one with a longer leash
        // comes from further, with the fight where it was.
        let mut long = helper(3, at(0.0, 0.0));
        long.mob.leash = Some(60.0);
        assert_eq!(
            joins(&long, &[&fight], at(50.0, 0.0), &ground),
            Some(PLAYER)
        );
        assert_eq!(joins(&long, &[&fight], at(55.0, 0.0), &ground), None);
        // Somebody a mob's own scan passes over (Hide, a body nothing can
        // touch) is not noticed through a fight either: such a fight is none
        // to take up.
        let inside = at(20.0, 0.0);
        let now = Instant::now();
        let hidden = Fights::of([&fight].into_iter(), &[(PLAYER, inside)], &[PLAYER], now);
        assert!(hidden.is_empty());
        // Nor somebody who is not there to fight: dead, gone, out of the
        // world (the AI's list does not have them).
        assert!(Fights::of([&fight].into_iter(), &[], &[], now).is_empty());
        let other = [(PLAYER + 1, inside)];
        assert!(Fights::of([&fight].into_iter(), &other, &[], now).is_empty());
        assert_eq!(joins(&me, &[&fight], inside, &ground), Some(PLAYER));
    }

    #[test]
    fn only_a_creature_standing_idle_helps() {
        let ground = open();
        let fight = fighter(1, at(0.0, 0.0), PLAYER);
        let player = at(0.0, 2.0);
        let now = Instant::now();
        let idle = || helper(2, at(3.0, 0.0));
        assert_eq!(joins(&idle(), &[&fight], player, &ground), Some(PLAYER));
        // On its way home it evades and heals first.
        let mut home = idle();
        home.transition(EnemyState::Leash, now);
        assert_eq!(joins(&home, &[&fight], player, &ground), None);
        // In a fight of its own it has a target.
        let mut busy = idle();
        busy.target = Some(99);
        busy.transition(EnemyState::Chase, now);
        assert_eq!(joins(&busy, &[&fight], player, &ground), None);
        // Dead.
        let mut dead = idle();
        dead.transition(EnemyState::Dead, now);
        assert_eq!(joins(&dead, &[&fight], player, &ground), None);
        // Somebody's pet.
        let mut pet = idle();
        pet.owner = Some(PLAYER);
        assert_eq!(joins(&pet, &[&fight], player, &ground), None);
        // Asleep, and stunned.
        let under = |kind: CcKind| {
            let mut e = idle();
            e.apply_cc(ActiveCc {
                kind,
                remaining: 10.0,
            });
            e
        };
        let asleep = under(CcKind::Mez);
        assert!(asleep.is_mezzed());
        assert_eq!(joins(&asleep, &[&fight], player, &ground), None);
        let stunned = under(CcKind::Stun);
        assert!(stunned.is_stunned());
        assert_eq!(joins(&stunned, &[&fight], player, &ground), None);
        // Rooted, it takes the fight up, and stands where it is held
        // (`tick_chase`).
        let rooted = under(CcKind::Root);
        assert!(rooted.is_rooted());
        assert_eq!(joins(&rooted, &[&fight], player, &ground), Some(PLAYER));
    }

    #[test]
    fn a_fight_is_a_creature_of_a_faction_after_somebody() {
        let now = Instant::now();
        let fight = fighter(1, at(0.0, 0.0), PLAYER);
        let mut striking = fighter(2, at(1.0, 0.0), PLAYER);
        striking.transition(EnemyState::Attack, now);
        let idle = helper(3, at(2.0, 0.0));
        let mut going_home = fighter(4, at(3.0, 0.0), PLAYER);
        going_home.transition(EnemyState::Leash, now);
        let mut dead = fighter(5, at(4.0, 0.0), PLAYER);
        dead.transition(EnemyState::Dead, now);
        let mut charmed = fighter(6, at(5.0, 0.0), PLAYER);
        charmed.owner = Some(PLAYER);
        let mut no_target = fighter(7, at(6.0, 0.0), PLAYER);
        no_target.target = None;
        let mut no_faction = fighter(8, at(7.0, 0.0), PLAYER);
        no_faction.mob.faction = None;
        let all = [
            &fight,
            &striking,
            &idle,
            &going_home,
            &dead,
            &charmed,
            &no_target,
            &no_faction,
        ];
        let fights = fights(&all, at(0.0, 2.0));
        let mut ids: Vec<u64> = fights.by_faction[GNOLLS]
            .iter()
            .map(|f| f.fighter)
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![fight.id, striking.id]);
        assert_eq!(fights.by_faction.len(), 1);
        assert!(!fights.is_empty());
        assert!(self::fights(&[&idle, &going_home], at(0.0, 2.0)).is_empty());
    }

    /// A creature held from its target is in no fight to take up: a gnoll
    /// runs at somebody on a top it cannot get onto, and its kind beside the
    /// way comes with it while it runs and for its second at the foot. Once
    /// it evades, one that stands idle beside it (come home from giving up,
    /// or new there) has nothing to take up, so a fight that cannot be won
    /// does not go round the camp.
    #[test]
    fn a_creature_held_from_its_target_is_no_fight_to_take_up() {
        // A block 3 m high, 4 m across; the player on top of it.
        let ground = with(&[Prism::rect(-2.0, -2.0, 2.0, 2.0, 0.0, 3.0)]);
        let player = Vec3f {
            x: 0.0,
            y: 3.0,
            z: 0.0,
        };
        let targets = [(PLAYER, player)];
        let start = Instant::now();
        let mut gnoll = fighter(1, at(-8.0, 0.0), PLAYER);
        let idler = helper(2, at(-6.0, 3.0));
        let mut now = start;
        let taken_up = |gnoll: &Entity, now: Instant| {
            Fights::of([gnoll].into_iter(), &targets, &[], now).fight_to_join(&idler, &ground)
        };
        // On its way, it is a fight.
        assert!(!gnoll.is_evading(now));
        assert_eq!(taken_up(&gnoll, now), Some(PLAYER));
        // Tick by tick for five seconds: it is a fight for exactly as long
        // as it does not evade, which is its run and its second at the foot,
        // held; and none from then on.
        let (mut held_and_a_fight, mut evading) = (0, 0);
        for _ in 0..100 {
            now += TICK;
            gnoll.tick_ai(&targets, &[], &[], TICK.as_secs_f32(), now, &ground);
            assert_eq!(gnoll.state, EnemyState::Chase, "still after them");
            assert!(
                idler.pos.distance_to(gnoll.pos) <= 15.0 && ground.can_see(idler.pos, gnoll.pos),
                "in its range and its sight throughout"
            );
            if gnoll.is_evading(now) {
                evading += 1;
                assert_eq!(taken_up(&gnoll, now), None, "it evades: no fight");
            } else {
                assert_eq!(taken_up(&gnoll, now), Some(PLAYER), "open: a fight");
                held_and_a_fight += usize::from(gnoll.stuck.is_some());
            }
        }
        assert!(
            held_and_a_fight >= 10,
            "held and still a fight for its second at the foot: {held_and_a_fight} ticks"
        );
        assert!(evading >= 20, "and then it evades: {evading} ticks");
        assert!(gnoll.is_evading(now));
    }

    #[test]
    fn the_nearest_fight_is_the_one_it_takes_up_whatever_the_order() {
        let ground = open();
        let me = helper(9, at(0.0, 0.0));
        let near = fighter(1, at(4.0, 0.0), PLAYER);
        let far = fighter(2, at(-9.0, 0.0), PLAYER + 1);
        let targets = [(PLAYER, at(4.0, 2.0)), (PLAYER + 1, at(-9.0, 2.0))];
        let now = Instant::now();
        for order in [[&near, &far], [&far, &near]] {
            let mut fights = Fights::of(order.into_iter(), &targets, &[], now);
            assert_eq!(fights.fight_to_join(&me, &ground), Some(PLAYER));
        }
        // Two as near: the lower id's.
        let twin = fighter(3, at(-4.0, 0.0), PLAYER + 1);
        let targets = [(PLAYER, at(4.0, 2.0)), (PLAYER + 1, at(-4.0, 2.0))];
        for order in [[&near, &twin], [&twin, &near]] {
            let mut fights = Fights::of(order.into_iter(), &targets, &[], now);
            assert_eq!(fights.fight_to_join(&me, &ground), Some(PLAYER));
        }
        // Of six, the four nearest are weighed, in whatever order they come:
        // the two furthest are the only ones in the open, so it has noticed
        // nothing (the wall hides the four nearest and whom they are with).
        let ground = walled(2.0, -30.0, 30.0);
        let hidden: Vec<Entity> = (0..4)
            .map(|i| fighter(10 + i, at(4.0, i as f32), PLAYER + 10 + i))
            .collect();
        let open_far: Vec<Entity> = (0..2)
            .map(|i| fighter(20 + i, at(-12.0, i as f32), PLAYER + 20 + i))
            .collect();
        let mut targets: Vec<(EntityId, Vec3f)> = (0..4)
            .map(|i| (PLAYER + 10 + i, at(5.0, i as f32)))
            .collect();
        targets.extend((0..2).map(|i| (PLAYER + 20 + i, at(-12.0, 2.0 + i as f32))));
        let forward: Vec<&Entity> = hidden.iter().chain(open_far.iter()).collect();
        let backward: Vec<&Entity> = forward.iter().rev().copied().collect();
        for order in [forward, backward] {
            let mut fights = Fights::of(order.into_iter(), &targets, &[], now);
            assert_eq!(fights.fight_to_join(&me, &ground), None);
            assert_eq!(fights.sights_asked(), SIGHTS_A_CREATURE_MOST);
        }
    }

    #[test]
    fn a_creature_weighs_a_few_fights_and_a_tick_asks_only_so_many_sights() {
        // Six fights it cannot see, nearer than one it can, each with
        // somebody else behind the wall: it weighs the nearest four, sees
        // none of them or whom they are with, and has noticed nothing this
        // tick (two sights a fight, eight in all).
        let ground = walled(2.0, -30.0, 30.0);
        let me = helper(99, at(0.0, 0.0));
        let now = Instant::now();
        let behind: Vec<Entity> = (0..6)
            .map(|i| fighter(10 + i, at(4.0, i as f32 - 3.0), PLAYER + 10 + i))
            .collect();
        let open_fight = fighter(1, at(-10.0, 0.0), PLAYER + 1);
        let mut targets = vec![(PLAYER + 1, at(-10.0, 2.0))];
        targets.extend((0..6).map(|i| (PLAYER + 10 + i, at(5.0, i as f32 - 3.0))));
        let mut all: Vec<&Entity> = behind.iter().collect();
        all.push(&open_fight);
        let mut fights = Fights::of(all.into_iter(), &targets, &[], now);
        assert_eq!(fights.fight_to_join(&me, &ground), None);
        assert_eq!(fights.sights_asked(), SIGHTS_A_CREATURE_MOST);
        assert_eq!(fights.weighed(), 7, "one for each fight of its kind");
        // Four fights with ONE body it cannot see: whether it sees them is
        // asked once, and each of the four in the fight once.
        let one_target = [(PLAYER, at(5.0, 0.0))];
        let crowd: Vec<Entity> = (0..4)
            .map(|i| fighter(20 + i, at(4.0, i as f32), PLAYER))
            .collect();
        let mut fights = Fights::of(crowd.iter(), &one_target, &[], now);
        assert_eq!(fights.fight_to_join(&me, &ground), None);
        assert_eq!(fights.sights_asked(), FIGHTS_WEIGHED_MOST + 1);
        // With only the fight in the open to weigh, it takes it up at the
        // first sight asked.
        let mut fights = Fights::of([&open_fight].into_iter(), &targets, &[], now);
        assert_eq!(fights.fight_to_join(&me, &ground), Some(PLAYER + 1));
        assert_eq!(fights.sights_asked(), 1);

        // A tick asks `SIGHTS_A_TICK_MOST` and no more, however many stand
        // idle behind the wall; and once they are spent it weighs nothing
        // more either.
        let hid = fighter(1, at(4.0, 0.0), PLAYER);
        let mut fights = Fights::of([&hid].into_iter(), &one_target, &[], now);
        for asked in 0..SIGHTS_A_TICK_MOST / 2 {
            assert!(
                fights.sights_asked() < SIGHTS_A_TICK_MOST,
                "two sights each"
            );
            let idler = helper(100 + asked as u64, at(0.0, 0.0));
            assert_eq!(fights.fight_to_join(&idler, &ground), None);
        }
        assert_eq!(
            fights.sights_asked(),
            SIGHTS_A_TICK_MOST,
            "two sights each, and a tick weighs enough fights to spend its sights"
        );
        let weighed = fights.weighed();
        // One that would have joined, asked after the tick's sights are
        // spent, is not answered in this tick and costs it nothing...
        let open_ground = open();
        let late = helper(500, at(0.0, 0.0));
        assert_eq!(fights.fight_to_join(&late, &open_ground), None);
        assert_eq!(fights.sights_asked(), SIGHTS_A_TICK_MOST);
        assert_eq!(fights.weighed(), weighed);
        // ...and is in the next.
        let mut next_tick = Fights::of([&hid].into_iter(), &one_target, &[], now);
        assert_eq!(next_tick.fight_to_join(&late, &open_ground), Some(PLAYER));

        // The last sight of a tick is the last: one that does not see its
        // kind, and would see whom the fight is with, is not answered on a
        // sight the tick does not have. (The wall ends at z = 1: the one in
        // the fight is behind it, whom it is with in the open past its end.)
        let ends = walled(0.0, -30.0, 1.0);
        let in_the_open = [(PLAYER, at(4.0, 8.0))];
        let mut fights = Fights::of([&hid].into_iter(), &in_the_open, &[], now);
        // One that stands beside the fight sees it at the first sight...
        let beside = helper(600, at(4.0, -3.0));
        assert_eq!(fights.fight_to_join(&beside, &ends), Some(PLAYER));
        assert_eq!(fights.sights_asked(), 1);
        // ...and one west of the wall at its second, while the tick has two.
        let west = helper(601, at(-4.0, 0.0));
        for _ in 0..(SIGHTS_A_TICK_MOST - 1) / 2 {
            assert_eq!(fights.fight_to_join(&west, &ends), Some(PLAYER));
        }
        assert_eq!(fights.sights_asked(), SIGHTS_A_TICK_MOST - 1);
        assert_eq!(fights.fight_to_join(&west, &ends), None);
        assert_eq!(fights.sights_asked(), SIGHTS_A_TICK_MOST);
    }

    /// A tick measures only so many fights against the creatures that ask:
    /// in a crowd (a GM's), those asked last are not answered this tick.
    #[test]
    fn a_tick_weighs_only_so_many_fights() {
        let ground = open();
        let now = Instant::now();
        let targets = [(PLAYER, at(62.0, 3.0))];
        // 100 fights of its kind, all far out of its range.
        let crowd: Vec<Entity> = (0..100)
            .map(|i| fighter(1000 + i, at(60.0, (i % 10) as f32), PLAYER))
            .collect();
        let mut fights = Fights::of(crowd.iter(), &targets, &[], now);
        let me = helper(1, at(-60.0, 0.0));
        let fits = WEIGHED_A_TICK_MOST / 100;
        for _ in 0..fits {
            assert_eq!(fights.fight_to_join(&me, &ground), None);
        }
        assert_eq!(fights.weighed(), fits * 100);
        // The next one to ask is not measured at all, though a fight stands
        // beside it.
        let beside = helper(2, at(60.0, 3.0));
        assert_eq!(fights.fight_to_join(&beside, &ground), None);
        assert_eq!(fights.weighed(), fits * 100);
        let mut next_tick = Fights::of(crowd.iter(), &targets, &[], now);
        assert_eq!(next_tick.fight_to_join(&beside, &ground), Some(PLAYER));
    }

    /// Every creature the zone itself spawns that helps at all, asking all it
    /// may in one tick, asks less than a tick answers: none of them is ever
    /// kept waiting by the rest. (A crowd a GM spawns can be.) A pack's slot
    /// is as many creatures as the pack has members.
    #[test]
    fn the_zones_own_creatures_never_wait_for_a_tick() {
        let camps = crate::world::zones::load_camps();
        let roamers = roam::load(None);
        // (its faction, whether it helps), once for every body the zone
        // spawns.
        let bodies: Vec<(Option<&str>, bool)> = camps
            .iter()
            .map(|c| (&c.mob, 1))
            .chain(roamers.iter().map(|r| (&r.mob, r.pack)))
            .flat_map(|(mob, heads)| {
                std::iter::repeat_n((mob.faction.as_deref(), mob.assist.is_some()), heads)
            })
            .collect();
        let helpers = bodies.iter().filter(|(_, helps)| *helps).count();
        assert!(helpers > 0, "somebody in the zone helps its kind");
        assert!(
            helpers * SIGHTS_A_CREATURE_MOST <= SIGHTS_A_TICK_MOST,
            "{helpers} creatures help: raise SIGHTS_A_TICK_MOST with the tables"
        );
        // Every helper measured against every creature of its faction, all
        // of them in a fight at once.
        let weighed: usize = bodies
            .iter()
            .filter(|(_, helps)| *helps)
            .map(|(faction, _)| bodies.iter().filter(|(f, _)| f == faction).count())
            .sum();
        assert!(
            weighed <= WEIGHED_A_TICK_MOST,
            "{weighed} fights weighed: raise WEIGHED_A_TICK_MOST with the tables"
        );
    }

    /// One that has come to help is itself a fight others take up: three in
    /// a line 12 m apart, the first one struck. The second comes; the third,
    /// 24 m from the first, has noticed nothing until the second is in the
    /// fight, and then comes for the same body.
    #[test]
    fn one_that_came_to_help_is_a_fight_its_kind_takes_up() {
        let ground = open();
        let map = RoamMap::build(&ground, (0.0, 0.0));
        let now = Instant::now();
        let player = at(0.0, 5.0);
        let first = fighter(1, at(0.0, 0.0), PLAYER);
        let mut second = helper(2, at(12.0, 0.0));
        let third = helper(3, at(24.0, 0.0));
        assert_eq!(joins(&third, &[&first, &second], player, &ground), None);
        let target = joins(&second, &[&first], player, &ground).expect("the second comes");
        second.help_kin(target, &map, now);
        assert_eq!(
            joins(&third, &[&first, &second], player, &ground),
            Some(PLAYER)
        );
    }

    /// Helping is noticing: a creature that came to help is in the state of
    /// one whose own scan found that target, to the last field. So nothing
    /// that judges whether it can get to its target (rule C5) can tell the
    /// two apart, and whoever it came for is on no list of its: not hunted
    /// once somebody else has drawn it off, and answering for nothing.
    #[test]
    fn one_that_helps_is_as_one_that_noticed_its_target_itself() {
        let ground = open();
        let map = RoamMap::build(&ground, (0.0, 0.0));
        let now = Instant::now();
        let player = at(5.0, 0.0);
        let targets = [(PLAYER, player)];
        // One notices the player itself (5 m off, inside its 14 m).
        let mut noticed = helper(2, at(0.0, 0.0));
        noticed.tick_ai(&targets, &[], &[], 0.05, now, &ground);
        assert_eq!(noticed.state, EnemyState::Chase);
        noticed.tick_ai(&targets, &[], &[], 0.05, now, &ground);
        // Its twin is handed the player by a fight, and takes the same first
        // step of the chase (in the tick it joins: one tick sooner).
        let mut helped = helper(2, at(0.0, 0.0));
        helped.help_kin(PLAYER, &map, now);
        helped.tick_ai(&targets, &[], &[], 0.05, now, &ground);
        assert!(helped.threat.is_empty(), "it holds no hate for them");
        assert_eq!(format!("{helped:?}"), format!("{noticed:?}"));
        // A creature of a camp keeps its home: its fight began where it
        // stood, which is where it lives.
        assert_eq!(helped.spawn_pos.distance_to(at(0.0, 0.0)), 0.0);
        // A pack's join is the one that leaves a token (unchanged).
        let mut packmate = helper(3, at(0.0, 0.0));
        packmate.join_pack_fight(PLAYER, &map, now);
        assert_eq!(packmate.threat.get(&PLAYER), Some(&roam::PACK_JOIN_THREAT));
    }
}
