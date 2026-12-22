//! [`Graph`]: the dependencies of a batch, for the executors.
//!
//! Every task counts what it still waits for and lists who waits for it. A task done counts its
//! waiters down; one that reaches zero may run. Whatever never does is in a cycle.

use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::AtomicU32;
#[cfg(feature = "std")]
use core::sync::atomic::Ordering;

use crate::{BoxExecute, Dependency, Execute};

/// Who waits for whom. Nodes are the tasks of the batch, by place, then the works they brought.
pub(crate) struct Graph {
    tasks: usize,
    /// The node of each work, by key.
    keys: Keys,
    /// Empty while nothing depends on anything.
    nodes: Vec<Node>,
    /// The waiters of all nodes, each node's in a linked list.
    waiters: Vec<Waiter>,
}

struct Node {
    /// Dependencies not done yet, and [`FAILED`].
    pending: AtomicU32,
    /// The last one added to `waiters` for this node, or `NONE`.
    waiter: u32,
}

impl Node {
    fn free() -> Self {
        Self { pending: AtomicU32::new(0), waiter: NONE }
    }
}

struct Waiter {
    node: u32,
    next: u32,
}

/// No waiter. Places are `u32`: the graph of a large batch stays in the cache longer.
pub(crate) const NONE: u32 = u32::MAX;

/// Set in `pending` once a dependency panicked: the task is not to run.
const FAILED: u32 = 1 << 31;

fn place(at: usize) -> u32 {
    u32::try_from(at).ok().filter(|&at| at < FAILED).expect("a batch has fewer than 2^31 dependencies")
}

impl Graph {
    /// Asks every task, and every work they bring, for its dependencies. Gives the works too:
    /// work `i` is node `tasks + i`.
    pub(crate) fn of<'t, E: Execute<'t>>(tasks: &mut [E]) -> (Self, Vec<BoxExecute<'t>>) {
        let mut graph = Self { tasks: tasks.len(), keys: Keys::default(), nodes: Vec::new(), waiters: Vec::new() };
        let mut works = Vec::new();
        for (at, task) in tasks.iter_mut().enumerate() {
            while let Some(dep) = task.depend() {
                graph.wait(at, dep, &mut works);
            }
        }
        let mut i = 0;
        while i < works.len() {
            while let Some(dep) = works[i].depend() {
                graph.wait(graph.tasks + i, dep, &mut works);
            }
            i += 1;
        }
        (graph, works)
    }

    /// `node` waits for `dep`.
    fn wait<'t>(&mut self, node: usize, dep: Dependency<'t>, works: &mut Vec<BoxExecute<'t>>) {
        if self.nodes.is_empty() {
            self.nodes.resize_with(self.tasks, Node::free);
            // One allocation in the usual case of about one dependency per task.
            self.waiters.reserve(self.tasks);
        }
        let on = match dep {
            Dependency::Task(at) => {
                assert!(at < self.tasks, "no task {at} in a batch of {}", self.tasks);
                at
            }
            Dependency::Work(key, work) => match self.keys.get(key) {
                Some(at) => at,
                None if work.finished() => return,
                None => {
                    let at = self.nodes.len();
                    self.keys.insert(key, at);
                    self.nodes.push(Node::free());
                    works.push(work);
                    at
                }
            },
        };
        *self.nodes[node].pending.get_mut() += 1;
        let next = core::mem::replace(&mut self.nodes[on].waiter, place(self.waiters.len()));
        self.waiters.push(Waiter { node: place(node), next });
    }

    /// Nothing depends on anything.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The tasks and the works, or 0 if [`is_empty`](Self::is_empty).
    #[cfg(feature = "std")]
    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    /// `at` waits for nothing (more).
    pub(crate) fn is_free(&mut self, at: usize) -> bool {
        *self.nodes[at].pending.get_mut() == 0
    }

    /// Counts down who waits for `at`; those that wait for nothing more are `ready`.
    pub(crate) fn done(&mut self, at: usize, mut ready: impl FnMut(usize)) {
        for node in waiters(&self.waiters, self.nodes[at].waiter) {
            let pending = self.nodes[node].pending.get_mut();
            *pending -= 1;
            if *pending == 0 {
                ready(node);
            }
        }
    }

    /// [`done`](Self::done) from any thread. If `at` did not run, its waiters have
    /// [`failed`](Self::failed); they are `ready` all the same, to be passed over.
    #[cfg(feature = "std")]
    pub(crate) fn done_shared(&self, at: usize, ran: bool, mut ready: impl FnMut(usize)) {
        if self.is_empty() {
            return;
        }
        for node in waiters(&self.waiters, self.nodes[at].waiter) {
            let pending = &self.nodes[node].pending;
            if !ran {
                pending.fetch_or(FAILED, Ordering::Relaxed);
            }
            if pending.fetch_sub(1, Ordering::AcqRel) & !FAILED == 1 {
                ready(node);
            }
        }
    }

    /// Something `at` waited for did not run. Known once `at` is ready.
    #[cfg(feature = "std")]
    pub(crate) fn failed(&self, at: usize) -> bool {
        self.nodes.get(at).is_some_and(|n| n.pending.load(Ordering::Relaxed) & FAILED != 0)
    }
}

/// The nodes in the list that starts at `first`.
fn waiters(all: &[Waiter], first: u32) -> impl Iterator<Item = usize> + '_ {
    let get = |at: u32| all.get(at as usize);
    core::iter::successors(get(first), move |w| get(w.next)).map(|w| w.node as usize)
}

/// Key to node: a hash table with linear probing, at most half full.
#[derive(Default)]
struct Keys {
    /// `(key, node + 1)`, or `node` 0 where free. The length is a power of two (or none yet).
    slots: Vec<(u64, usize)>,
    len: usize,
}

impl Keys {
    /// Where `key` is, or the free slot it would go to. There must be a free slot.
    #[inline]
    fn slot(&self, key: u64) -> usize {
        let mask = self.slots.len() - 1;
        // The product's high half depends on every bit of the key.
        let wide = u128::from(key ^ 0x9E37_79B9_7F4A_7C15) * 0xD6E8_FEB8_6659_FD93;
        #[allow(clippy::cast_possible_truncation)] // masked anyway
        let mut i = ((wide >> 64) ^ wide) as usize & mask;
        while self.slots[i].1 != 0 && self.slots[i].0 != key {
            i = (i + 1) & mask;
        }
        i
    }

    fn get(&self, key: u64) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        self.slots[self.slot(key)].1.checked_sub(1)
    }

    /// Adds a key that is not there.
    fn insert(&mut self, key: u64, node: usize) {
        if 2 * (self.len + 1) > self.slots.len() {
            let new = vec![(0, 0); (2 * self.slots.len()).max(16)];
            for old in core::mem::replace(&mut self.slots, new) {
                if old.1 != 0 {
                    let i = self.slot(old.0);
                    self.slots[i] = old;
                }
            }
        }
        let i = self.slot(key);
        self.slots[i] = (key, node + 1);
        self.len += 1;
    }
}
