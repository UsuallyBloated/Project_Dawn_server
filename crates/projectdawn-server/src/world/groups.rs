//! Track 6 sub-task 5 — server-authoritative group state.
//!
//! Groups are ephemeral (in-memory only). On any member's disconnect
//! the group either continues with the remaining members or dissolves
//! if only one (or zero) members remain. No DB persistence in Track
//! 6; persistent guild state is a later track.
//!
//! Invite flow:
//!   1. Inviter sends `ClientWorldMsg::GroupInvite { name }`.
//!   2. Server resolves `name` → invitee char_id, stores a pending
//!      invite mapping invitee → inviter's group (or a fresh group
//!      if inviter is solo), forwards `ServerWorldMsg::GroupInvited
//!      { from_id, from_name }` to the invitee.
//!   3. Invitee sends `ClientWorldMsg::GroupAcceptInvite { from }`.
//!   4. Server validates the pending invite, adds invitee to the
//!      group, fans `GroupRoster` to every member.
//!
//! XP split:
//!   On enemy kill credit, if the killer is grouped, divide
//!   `mob.xp × (1.0 + GROUP_BONUS)` evenly among online members.
//!   Solo killer: full XP, no bonus.

use renet::ClientId;
use std::collections::HashMap;

/// Group XP bonus multiplier. 0.20 = 20% extra XP shared across the
/// group on kill, matching `autoloads/group_manager.gd`'s legacy
/// constant.
pub const GROUP_XP_BONUS: f32 = 0.20;

pub type GroupId = u64;

/// How a group distributes loot from kills its members are credited
/// with. Round Robin (default) rotates item-loot turns per corpse and
/// auto-splits coin among nearby members; Free-for-all lets any member
/// take any item (master-looter style) and gives all coin to the looter.
/// See `docs/design/group_loot_and_coin.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LootMode {
    #[default]
    RoundRobin,
    FreeForAll,
}

impl LootMode {
    /// Wire encoding for the group roster. 0 = Round Robin, 1 = FFA.
    pub fn to_u8(self) -> u8 {
        match self {
            LootMode::RoundRobin => 0,
            LootMode::FreeForAll => 1,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => LootMode::FreeForAll,
            _ => LootMode::RoundRobin,
        }
    }

    /// The mode's name in a chat line (the client's `/loot` readout spells
    /// them the same way).
    pub fn name(self) -> &'static str {
        match self {
            LootMode::RoundRobin => "Round Robin",
            LootMode::FreeForAll => "Free-for-all",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Group {
    pub id: GroupId,
    pub leader: ClientId,
    pub members: Vec<ClientId>,
    /// Loot distribution rule for this group. Leader-set; defaults to
    /// Round Robin.
    pub loot_mode: LootMode,
    /// Round-robin pointer: index into `members` for the next corpse
    /// assignment. Advanced as corpses are assigned (Layer 3).
    pub loot_turn: usize,
}

#[derive(Debug, Default)]
pub struct GroupManager {
    next_id: GroupId,
    pub groups: HashMap<GroupId, Group>,
    /// char_id → group_id reverse index.
    pub member_to_group: HashMap<ClientId, GroupId>,
    /// invitee char_id → (inviter char_id, group_id). The invitee
    /// confirms by sending GroupAcceptInvite{from: inviter}; matching
    /// is by the inviter id stored here. Whoever leaves a group takes
    /// their invitations to it with them (`leave`): until 2026-12-31 they
    /// stood, and a group could be joined that had put out whoever asked.
    pub pending_invites: HashMap<ClientId, (ClientId, GroupId)>,
}

impl GroupManager {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            ..Default::default()
        }
    }

    /// Create or fetch the inviter's group. If the inviter is solo,
    /// makes a new group with them as leader.
    pub fn group_for_or_new(&mut self, inviter: ClientId) -> GroupId {
        if let Some(&gid) = self.member_to_group.get(&inviter) {
            return gid;
        }
        let gid = self.next_id;
        self.next_id += 1;
        self.groups.insert(
            gid,
            Group {
                id: gid,
                leader: inviter,
                members: vec![inviter],
                loot_mode: LootMode::default(),
                loot_turn: 0,
            },
        );
        self.member_to_group.insert(inviter, gid);
        gid
    }

    /// Record a pending invite. Returns the group_id the invitee will
    /// join if they accept.
    pub fn record_invite(&mut self, inviter: ClientId, invitee: ClientId) -> GroupId {
        let gid = self.group_for_or_new(inviter);
        self.pending_invites.insert(invitee, (inviter, gid));
        gid
    }

    /// Process an accept. Returns the GroupId the invitee joined +
    /// the full new roster (for fan-out) on success. Returns None if
    /// no pending invite matched.
    ///
    /// Whoever has invited somebody, and not been answered, is on the books as
    /// a group of one, and in no group as far as they know: that is no reason
    /// to refuse them. Until 2026-12-31 it was, and two players who had invited
    /// one another could join nobody until they logged out.
    pub fn accept(&mut self, invitee: ClientId, from: ClientId) -> Option<GroupId> {
        let (recorded_inviter, gid) = self.pending_invites.remove(&invitee)?;
        if recorded_inviter != from {
            // Stale or wrong inviter — drop.
            return None;
        }
        if !self.groups.contains_key(&gid) {
            return None;
        }
        // Invitee already in a group? Reject — they need to /leave
        // first. (Could auto-leave but that's a design choice.)
        if let Some(own) = self.group_of(invitee) {
            if own.members.len() > 1 {
                return None;
            }
            let own = own.id;
            self.groups.remove(&own);
            self.member_to_group.remove(&invitee);
        }
        let group = self.groups.get_mut(&gid)?;
        group.members.push(invitee);
        self.member_to_group.insert(invitee, gid);
        Some(gid)
    }

    /// Remove a member from their group. If they're the leader and
    /// others remain, promote the next member. If only they were in
    /// the group (or none after removal), dissolve. Returns
    /// (GroupId, surviving_members, dissolved_flag). On dissolve the
    /// `surviving_members` Vec is the list of clients who need a
    /// "group dissolved" notification (0 or 1 entries). On non-dissolve
    /// it's the new roster.
    pub fn leave(&mut self, member: ClientId) -> Option<(GroupId, Vec<ClientId>, bool)> {
        let gid = self.member_to_group.remove(&member)?;
        self.pending_invites.remove(&member);
        // Nor is anybody asked in any more by somebody who is not in it.
        self.pending_invites.retain(|_, (by, _)| *by != member);
        let group = self.groups.get_mut(&gid)?;
        let place = group.members.iter().position(|&m| m == member);
        group.members.retain(|&m| m != member);
        // Whoever is next in turn moves up with the list. (Or a leader could
        // pass them over by putting out somebody listed before them.)
        if place.is_some_and(|place| place < group.loot_turn) {
            group.loot_turn -= 1;
        }
        if group.members.is_empty() || group.members.len() == 1 {
            // Dissolve. Remaining solo member (if any) gets cleared
            // from the lookup map so a future invite makes a new
            // group with them as leader.
            let remaining = group.members.clone();
            for m in &remaining {
                self.member_to_group.remove(m);
            }
            self.groups.remove(&gid);
            return Some((gid, remaining, true));
        }
        if group.leader == member {
            group.leader = group.members[0];
        }
        Some((gid, group.members.clone(), false))
    }

    /// Look up the group containing this member, if any.
    pub fn group_of(&self, member: ClientId) -> Option<&Group> {
        let gid = self.member_to_group.get(&member)?;
        self.groups.get(gid)
    }

    /// True if both members belong to the same group. The ALLY heal/buff
    /// PvP gate uses this so group-mates can always support each other,
    /// even when both have `/pvp` flagged on.
    pub fn same_group(&self, a: ClientId, b: ClientId) -> bool {
        match (self.member_to_group.get(&a), self.member_to_group.get(&b)) {
            (Some(ga), Some(gb)) => ga == gb,
            _ => false,
        }
    }

    /// Whether `member` is in the group `gid`, and it takes its loot as it
    /// comes.
    pub fn free_for_all(&self, gid: GroupId, member: ClientId) -> bool {
        self.groups.get(&gid).is_some_and(|group| {
            group.loot_mode == LootMode::FreeForAll && group.members.contains(&member)
        })
    }

    /// Pick the next Round-Robin loot recipient for a corpse of the group
    /// `gid`, advancing the turn pointer past them. `eligible`
    /// filters candidates (the caller checks online + in range). Returns
    /// `None` when there is no item-turn restriction — the group is no more
    /// or Free-for-all, or nobody is eligible — and
    /// the caller then lets anyone with loot rights take items.
    pub fn next_loot_turn(
        &mut self,
        gid: GroupId,
        eligible: impl Fn(ClientId) -> bool,
    ) -> Option<ClientId> {
        let group = self.groups.get_mut(&gid)?;
        if group.loot_mode != LootMode::RoundRobin {
            return None;
        }
        let n = group.members.len();
        if n == 0 {
            return None;
        }
        // Scan rotation order from the current pointer for the first
        // eligible member; advance the pointer just past them so the next
        // claimed corpse goes to someone else.
        for offset in 0..n {
            let idx = (group.loot_turn + offset) % n;
            let cand = group.members[idx];
            if eligible(cand) {
                group.loot_turn = (idx + 1) % n;
                return Some(cand);
            }
        }
        None
    }

    /// Transfer leadership to `new_leader` iff `current` is the present
    /// leader and `new_leader` is a member of the same group. Returns the
    /// group id on success (the caller re-fans the roster), `None`
    /// otherwise (not the leader / target not a member / ungrouped).
    pub fn pass_leadership(&mut self, current: ClientId, new_leader: ClientId) -> Option<GroupId> {
        let gid = *self.member_to_group.get(&current)?;
        let group = self.groups.get_mut(&gid)?;
        if group.leader != current || !group.members.contains(&new_leader) {
            return None;
        }
        group.leader = new_leader;
        Some(gid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first group there is.
    const GID: GroupId = 1;

    /// Build group {leader, members...} with the leader as member 0.
    fn grouped(gm: &mut GroupManager, leader: ClientId, members: &[ClientId]) {
        for &m in members {
            gm.record_invite(leader, m);
            let _ = gm.accept(m, leader);
        }
    }

    #[test]
    fn round_robin_rotates_through_members() {
        let mut gm = GroupManager::new();
        grouped(&mut gm, 1, &[2, 3]); // {1,2,3}, RR by default
        let seq = [
            gm.next_loot_turn(GID, |_| true),
            gm.next_loot_turn(GID, |_| true),
            gm.next_loot_turn(GID, |_| true),
            gm.next_loot_turn(GID, |_| true),
        ];
        assert_eq!(seq, [Some(1), Some(2), Some(3), Some(1)]);
    }

    /// Whoever is next stays next, whoever goes: listed before them, after
    /// them, or next themselves.
    #[test]
    fn nobody_is_passed_over_when_another_leaves() {
        for (turns, leaver, next) in [
            (2, 1, 3),
            (2, 2, 3),
            (2, 4, 3),
            (2, 3, 4),
            (3, 4, 1),
            (0, 4, 1),
        ] {
            let mut gm = GroupManager::new();
            grouped(&mut gm, 1, &[2, 3, 4]);
            for _ in 0..turns {
                gm.next_loot_turn(GID, |_| true);
            }
            gm.leave(leaver);
            let is_next = gm.next_loot_turn(GID, |_| true);
            assert_eq!(is_next, Some(next), "{turns} turns, and {leaver} leaves");
        }
    }

    /// Two who have invited one another can still be a group, and so can one
    /// nobody answered. Whoever is in a group of two has to leave it first.
    #[test]
    fn an_invitation_of_ones_own_is_no_group() {
        let mut gm = GroupManager::new();
        gm.record_invite(1, 2);
        let theirs = gm.record_invite(2, 1);
        assert_eq!(gm.accept(1, 2), Some(theirs));
        assert!(gm.same_group(1, 2));
        assert_eq!(gm.groups.len(), 1, "and there is no other");
        assert_eq!(gm.accept(2, 1), None, "what one invited two to is no more");
        assert!(gm.same_group(1, 2), "and nobody has left for it");

        gm.record_invite(3, 2);
        assert_eq!(gm.accept(2, 3), None);
        assert!(gm.same_group(1, 2) && !gm.same_group(2, 3));

        // To take up an invitation that is no more costs nobody their own:
        // not when its sender has left, nor when the group has gone with
        // somebody else.
        for (by, who_leaves, asked, guest) in [(5, 5, 4, 6), (10, 11, 8, 9)] {
            grouped(&mut gm, by, &[by + 1]);
            gm.record_invite(by, asked);
            gm.record_invite(asked, guest);
            gm.leave(who_leaves);
            assert!(gm.group_of(by).is_none(), "{by}'s group is no more");
            assert_eq!(gm.accept(asked, by), None);
            assert!(gm.accept(guest, asked).is_some(), "{asked} has theirs yet");
        }
    }

    /// An invitation is to a group its sender is in: whoever leaves it, or is
    /// put out of it, takes theirs along, and those of the others stand.
    #[test]
    fn an_invitation_goes_with_whoever_sent_it() {
        let mut gm = GroupManager::new();
        grouped(&mut gm, 1, &[2, 3]);
        gm.record_invite(3, 4);
        gm.record_invite(2, 5);
        gm.leave(3);
        assert_eq!(gm.accept(4, 3), None, "it was three's to send");
        assert_eq!(gm.group_of(4).map(|g| g.id), None);
        assert_eq!(gm.accept(5, 2), Some(GID), "and two is there yet");
    }

    #[test]
    fn ffa_group_has_no_turn() {
        let mut gm = GroupManager::new();
        grouped(&mut gm, 1, &[2]);
        let gid = *gm.member_to_group.get(&1).unwrap();
        gm.groups.get_mut(&gid).unwrap().loot_mode = LootMode::FreeForAll;
        assert_eq!(gm.next_loot_turn(GID, |_| true), None);
    }

    #[test]
    fn a_group_that_is_no_more_has_no_turn() {
        let mut gm = GroupManager::new();
        assert_eq!(gm.next_loot_turn(42, |_| true), None);
    }

    #[test]
    fn skips_ineligible_members() {
        let mut gm = GroupManager::new();
        grouped(&mut gm, 1, &[2, 3]); // {1,2,3}
                                      // Only 3 is eligible (e.g. the only one in range); the turn lands
                                      // on 3 and the pointer advances past it.
        assert_eq!(gm.next_loot_turn(GID, |c| c == 3), Some(3));
        assert_eq!(gm.next_loot_turn(GID, |_| true), Some(1));
    }

    #[test]
    fn pass_leadership_only_from_leader_to_member() {
        let mut gm = GroupManager::new();
        grouped(&mut gm, 1, &[2, 3]); // leader 1, members {1,2,3}
                                      // Non-leader can't pass.
        assert_eq!(gm.pass_leadership(2, 3), None);
        // Leader can't pass to a non-member.
        assert_eq!(gm.pass_leadership(1, 99), None);
        // Leader → member works and actually moves leadership.
        assert!(gm.pass_leadership(1, 2).is_some());
        assert_eq!(gm.group_of(1).unwrap().leader, 2);
        // The old leader can no longer pass.
        assert_eq!(gm.pass_leadership(1, 3), None);
    }
}
