use crate::{
    machine::{Machine, reg},
    threads::Wait,
};
use anyhow::Result;
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

fn ticket(x: u32) -> u32 {
    x & !0xff
}
fn through(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) as i32 <= 0
}

type Grant = Rc<Cell<Option<u32>>>;
struct Waiter {
    generation: u32,
    tid: u32,
    grant: Weak<Cell<Option<u32>>>,
}
struct Post {
    generation: u32,
    tid: Option<u32>,
    remaining: u32,
}
#[derive(Default)]
struct Condition {
    waiters: VecDeque<Waiter>,
    posts: VecDeque<Post>,
}
#[derive(Default)]
pub struct Psynch {
    rwlocks: BTreeMap<u32, RwLock>,
    mutex: BTreeMap<u32, BTreeSet<u32>>,
    conditions: BTreeMap<u32, Condition>,
}
impl Machine {
    pub fn psynch(&mut self, call: i32, args: [u32; 7]) -> Result<(u32, bool)> {
        let [addr, lgen, sgen, ugen, extra, _, unlock] = args;
        if self.u32(addr).is_err() {
            return Ok((14, true));
        }
        if call == 301 {
            let wait = Wait::Mutex(addr, ticket(lgen));
            if let Some(r) = self.poll_wait(&wait)? {
                return Ok(r);
            }
            self.block_io(wait);
            return Ok((0, false));
        }
        if call == 302 {
            self.threads.psynch.drop_mutex(addr, sgen);
            return Ok((0, false));
        }
        let generation = ticket(lgen);
        let mut deadline = None;
        let target = if call == 304 && extra != 0 {
            match self.thread_for_port(extra) {
                Some(tid) => Some(tid),
                None => return Ok((3, true)),
            }
        } else {
            None
        };
        if call == 305 {
            let sp = reg(&self.vm.cpu, 13);
            let Ok(time) = self.read(sp.wrapping_add(32), 12) else {
                return Ok((14, true));
            };
            let sec = i64::from_le_bytes(time[..8].try_into()?);
            let ns = u32::from_le_bytes(time[8..].try_into()?) & 0x3fffffff;
            if sec < 0
                || ns >= 1_000_000_000
                || !through(ticket(sgen).wrapping_add(256), generation)
            {
                return Ok((22, true));
            }
            if sec != 0 || ns != 0 {
                let Some(end) = self
                    .world
                    .clock
                    .now()
                    .checked_add(Duration::new(sec as u64, ns))
                else {
                    return Ok((22, true));
                };
                deadline = Some(end);
            }
            if extra != 0 {
                if self.u32(extra).is_err() {
                    return Ok((14, true));
                }
                self.threads.psynch.drop_mutex(extra, unlock);
            }
        }
        let state = &mut self.threads.psynch;
        let q = state.conditions.entry(addr).or_default();
        q.waiters.retain(|w| w.grant.strong_count() > 0);
        let mut pending = None;
        let result = match call {
            312 => {
                q.posts.retain(|p| !through(p.generation, ticket(args[5])));
                0
            }
            305 => {
                if let Some(i) = q.posts.iter().position(|p| {
                    through(generation, p.generation) && p.tid.is_none_or(|t| t == self.threads.tid)
                }) {
                    q.posts[i].remaining -= 1;
                    if q.posts[i].remaining == 0 {
                        q.posts.remove(i);
                    }
                    256 | if !q.posts.is_empty() {
                        2
                    } else {
                        u32::from(q.waiters.is_empty())
                    }
                } else {
                    let grant = Grant::default();
                    q.waiters.push_back(Waiter {
                        generation,
                        tid: self.threads.tid,
                        grant: Rc::downgrade(&grant),
                    });
                    pending = Some(Wait::Condition(addr, grant, deadline));
                    0
                }
            }
            303 | 304 => {
                let count = if call == 303 { ticket(ugen) >> 8 } else { 1 };
                if count > 65536 {
                    return Ok((16, true));
                }
                let mut released = 0;
                q.waiters.retain(|w| {
                    if released < count
                        && through(w.generation, generation)
                        && target.is_none_or(|t| t == w.tid)
                    {
                        if let Some(grant) = w.grant.upgrade() {
                            grant.set(Some(0));
                            released += 1;
                        }
                        false
                    } else {
                        true
                    }
                });
                if released < count {
                    q.posts.push_back(Post {
                        generation,
                        tid: target,
                        remaining: count - released,
                    });
                }
                released * 256
                    + if !q.waiters.is_empty() {
                        0
                    } else if q.posts.is_empty() {
                        1
                    } else {
                        2
                    }
            }
            _ => unreachable!(),
        };
        if q.posts.is_empty() && q.waiters.is_empty() {
            state.conditions.remove(&addr);
        }
        if let Some(wait) = pending {
            self.block_io(wait);
        }
        Ok((result, false))
    }
}
impl Psynch {
    fn drop_mutex(&mut self, addr: u32, generation: u32) {
        self.mutex
            .entry(addr)
            .or_default()
            .insert(ticket(generation).wrapping_add(256));
    }
    pub fn take_mutex(&mut self, addr: u32, generation: u32) -> Option<(u32, bool)> {
        let q = self.mutex.get_mut(&addr)?;
        let got = q.remove(&generation);
        if q.is_empty() {
            self.mutex.remove(&addr);
        }
        got.then_some((generation | 3, false))
    }
    pub fn poll_condition(
        &mut self,
        addr: u32,
        grant: &Grant,
        deadline: Option<Instant>,
        now: Instant,
    ) -> Option<(u32, bool)> {
        if let Some(value) = grant.get() {
            return Some((value, false));
        }
        if deadline.is_none_or(|t| t > now) {
            return None;
        }
        let mut errno = 60;
        if let Some(q) = self.conditions.get_mut(&addr) {
            q.waiters
                .retain(|w| w.grant.strong_count() > 0 && !w.grant.ptr_eq(&Rc::downgrade(grant)));
            if q.waiters.is_empty() {
                errno |= 256;
                if q.posts.is_empty() {
                    self.conditions.remove(&addr);
                }
            }
        }
        Some((errno, true))
    }
}

#[derive(Default)]
struct RwLock {
    waiters: BTreeMap<u32, (bool, Weak<Cell<Option<u32>>>)>,
    unlock: Option<(u32, u32)>,
    readers_open: bool,
    sequence: u32,
    next_sequence: u32,
    last_sequence: Option<u32>,
    initializing: bool,
}
impl RwLock {
    fn grant(&mut self) -> Option<u32> {
        let (first, last) = self.unlock?;
        let count = last.wrapping_sub(first) / 256 + 1;
        self.waiters.retain(|_, (_, q)| q.strong_count() > 0);
        // ugen counts completions. Readers can finish out of ticket order, so
        // the queued tickets need not cover every value from ugen+1 to lgen.
        if self.waiters.keys().filter(|&&t| through(t, last)).count() < count as usize {
            return None;
        }
        let mut ordered: Vec<_> = self.waiters.keys().copied().collect();
        ordered.sort_unstable_by_key(|t| t.wrapping_sub(last) as i32);
        let writer = self.waiters[&ordered[0]].0;
        let n = if writer {
            1
        } else {
            ordered.iter().take_while(|t| !self.waiters[t].0).count()
        };
        let grants: Vec<_> = ordered[..n]
            .iter()
            .filter_map(|t| self.waiters.remove(t)?.1.upgrade())
            .collect();
        let pending = self.waiters.values().any(|w| w.0);
        let value = 256 * n as u32 | if writer { 3 } else { 0 } | if pending { 5 } else { 0 };
        for grant in grants {
            grant.set(Some(value));
        }
        self.unlock = None;
        self.readers_open = !writer && !pending;
        self.last_sequence = Some(self.sequence);
        self.next_sequence = self.sequence.wrapping_add(ticket(value));
        self.initializing = false;
        Some(value)
    }
}
impl Machine {
    pub fn psynch_rw(
        &mut self,
        call: i32,
        addr: u32,
        lgen: u32,
        ugen: u32,
        flags: u32,
    ) -> Result<(u32, bool)> {
        if self.u32(addr).is_err() {
            return Ok((14, true));
        }
        let last = ticket(lgen);
        let q = self.threads.psynch.rwlocks.entry(addr).or_default();
        if lgen & 0x80 != 0 && !q.initializing {
            q.initializing = true;
            q.last_sequence = None;
            q.readers_open = false;
            q.unlock = None;
        }
        let mut grant = None;
        if call == 308 {
            let sequence = ticket(flags);
            if q.last_sequence
                .is_some_and(|previous| (ticket(ugen).wrapping_sub(previous) as i32) < 0)
            {
                return Ok((0, false));
            }
            if q.unlock.is_some() && !through(q.sequence, sequence) {
                return Ok((0, false));
            }
            let first = ticket(ugen).wrapping_add(256);
            if last.wrapping_sub(first) / 256 > 65535 {
                return Ok((22, true));
            }
            q.unlock = Some((first, last));
            q.sequence = sequence;
        } else {
            let writer = call == 307;
            if !writer
                && q.readers_open
                && lgen & 4 == 0
                && flags & 0x1c == 0
                && through(ticket(flags), q.next_sequence)
            {
                q.next_sequence = q.next_sequence.wrapping_add(256);
                return Ok((0x140, false));
            }
            if q.waiters
                .get(&last)
                .is_some_and(|(_, g)| g.strong_count() > 0)
            {
                return Ok((22, true));
            }
            let g = Grant::default();
            q.waiters.insert(last, (writer, Rc::downgrade(&g)));
            grant = Some(g);
        }
        let update = q.grant();
        if q.waiters.is_empty() && !q.readers_open && q.unlock.is_none() {
            self.threads.psynch.rwlocks.remove(&addr);
        }
        if let Some(g) = grant {
            if let Some(v) = g.get() {
                return Ok((v, false));
            }
            self.block_io(Wait::RwLock(g));
        }
        Ok((
            if call == 308 {
                update.unwrap_or(lgen)
            } else {
                0
            },
            false,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completed_readers_may_leave_a_gap_in_the_unlock_window() {
        let mut rw = RwLock {
            unlock: Some((0x300, 0x400)),
            ..Default::default()
        };
        let writer = Grant::default();
        let reader = Grant::default();
        rw.waiters.insert(0x200, (true, Rc::downgrade(&writer)));
        rw.waiters.insert(0x400, (false, Rc::downgrade(&reader)));
        assert_eq!(rw.grant(), Some(0x103));
        assert_eq!(writer.get(), Some(0x103));
        assert_eq!(reader.get(), None);
    }
    #[test]
    fn grants_follow_sequence_across_wrap_and_wait_for_missing_writer() {
        let mut rw = RwLock {
            unlock: Some((0xffff_ff00, 0x100)),
            ..Default::default()
        };
        let readers = [Grant::default(), Grant::default()];
        rw.waiters
            .insert(0xffff_ff00, (false, Rc::downgrade(&readers[0])));
        rw.waiters
            .insert(0x100, (false, Rc::downgrade(&readers[1])));
        rw.grant();
        assert_eq!(readers[0].get(), None);
        let writer = Grant::default();
        rw.waiters.insert(0, (true, Rc::downgrade(&writer)));
        rw.grant();
        assert_eq!(readers[0].get(), Some(261));
        assert_eq!(writer.get(), None);
        assert_eq!(readers[1].get(), None);
        rw.unlock = Some((0, 0x100));
        rw.grant();
        assert_eq!(writer.get(), Some(259));
        assert_eq!(readers[1].get(), None);
    }
}
