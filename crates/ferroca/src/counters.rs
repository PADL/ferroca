//! Counters, and the notifiers that controllers attach to them to be told how they go.
//!
//! AES70 keeps counter sets private: nobody is told that such a property has changed, only
//! what the counters' notifiers let through.

use crate::classes::{
    CounterNotifier, CounterSetAgent, MediaTransportApplication, NetworkApplication,
    NetworkInterface,
};
use crate::cm4::blob;
use crate::device::Inner;
use crate::object::Object;
use crate::session::Clock;
use crate::slots::Property;
use crate::sync::{Queue, Signal};
use crate::types::*;
use crate::wire::Parameters;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::{rc::Rc, vec::Vec};
use core::cell::RefCell;
use core::convert::Infallible;
use core::fmt;
use core::ops::RangeInclusive;
use core::pin::pin;
use core::time::Duration;
use futures_util::future::{pending, select};

/// The periods that a notifier takes, in seconds, other than zero for none. More often would
/// flood its subscribers.
const PERIODS: RangeInclusive<TimeInterval> = 0.1..=1e9;
/// How often counters are looked at for a notifier that tells as soon as they have gone far
/// enough.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// The most counters that a controller may give an agent.
const MAX_COUNTERS: usize = 256;

record! {
    /// What the ID of an endpoint's counter set is made of.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CounterSetOwner {
        pub owner_ono: ONo,
        pub property_id: PropertyID,
        pub endpoint_id: MediaStreamEndpointID,
    }
}

/// The endpoint that a set is of, or none if it is the object's own.
type Of = Option<MediaStreamEndpointID>;
/// A notifier, and a counter that it is attached to.
type Attachment = (ONo, CounterSetID, ID16);
/// By notifier.
type Updates = BTreeMap<ONo, Vec<CounterUpdate>>;

/// Brings an object's counters up to date with what the device has itself counted.
#[derive(Clone)]
struct Recount(Rc<RecountFn>);
type RecountFn = dyn Fn(&dyn Object);

impl fmt::Debug for Recount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Recount")
    }
}

/// What a device has told of its counters.
#[derive(Debug, Default)]
pub(crate) struct Counting {
    /// By the counters' owner: the value that each notifier last told of, or that there was
    /// when it was attached.
    told: RefCell<BTreeMap<ONo, BTreeMap<Attachment, u64>>>,
    last_updates: RefCell<Updates>,
    /// By the counters' owner. They are only called when somebody is to see the outcome.
    recounts: RefCell<BTreeMap<ONo, Recount>>,
    /// Or there is something new to tell of.
    filters_changed: Signal,
    /// The sessions, the first of which keeps time for them all.
    timekeepers: Rc<Queue>,
}

fn own_set(object: &dyn Object) -> Option<&Property<CounterSet>> {
    let interface = object.cast::<NetworkInterface>().map(|o| &o.counter_set);
    interface
        .or_else(|| object.cast::<NetworkApplication>().map(|o| &o.counter_set))
        .or_else(|| object.cast::<CounterSetAgent>().map(|o| &o.counter_set))
}

fn endpoint_sets(
    object: &dyn Object,
) -> Option<&Property<BTreeMap<MediaStreamEndpointID, CounterSet>>> {
    let application = object.cast::<MediaTransportApplication>()?;
    Some(&application.endpoint_counter_sets)
}

fn each_set(object: &dyn Object, mut visit: impl FnMut(&CounterSet)) {
    if let Some(set) = own_set(object) {
        visit(&set.borrow());
    }
    if let Some(sets) = endpoint_sets(object) {
        sets.borrow().values().for_each(visit);
    }
}

fn edit_each_set(object: &dyn Object, mut edit: impl FnMut(Of, &mut CounterSet)) {
    if let Some(set) = own_set(object) {
        set.edit_quietly(|set| edit(None, set));
    }
    if let Some(sets) = endpoint_sets(object) {
        sets.edit_quietly(|sets| sets.iter_mut().for_each(|(id, set)| edit(Some(*id), set)));
    }
}

/// Gives those sets an ID that the device left without.
fn name_sets(object: &dyn Object) {
    let owner_ono = object.root().ono();
    let own = own_set(object).map(|set| set.id());
    let endpoints = endpoint_sets(object).map(|sets| sets.id());
    edit_each_set(object, |of, set| {
        if !set.id.is_empty() {
            return;
        }
        set.id = match (of, own, endpoints) {
            (Some(endpoint_id), _, Some(property_id)) => blob(&CounterSetOwner {
                owner_ono,
                property_id,
                endpoint_id,
            }),
            (_, Some(property_id), _) => blob(&(owner_ono, property_id)),
            _ => return,
        };
    });
}

/// Whether a property is one that holds counter sets.
pub(crate) fn is_private(object: &dyn Object, property: PropertyID) -> bool {
    own_set(object).is_some_and(|set| set.id() == property)
        || endpoint_sets(object).is_some_and(|sets| sets.id() == property)
}

fn passes(filter: &CounterNotifierFilterParameters, value: u64) -> bool {
    let threshold = filter.threshold;
    match filter.operator {
        RelationalOperator::None => true,
        RelationalOperator::Equality => value == threshold,
        RelationalOperator::Inequality => value != threshold,
        RelationalOperator::GreaterThan => value > threshold,
        RelationalOperator::GreaterThanOrEqual => value >= threshold,
        RelationalOperator::LessThan => value < threshold,
        RelationalOperator::LessThanOrEqual => value <= threshold,
    }
}

/// How often a notifier is to tell of its counters. The device may have set anything.
fn period(notifier: &CounterNotifier) -> Option<Duration> {
    let period = notifier.filter_parameters.borrow().period;
    let is_period = period.is_finite() && period > 0.0;
    is_period.then(|| Duration::from_secs_f32(period.clamp(*PERIODS.start(), *PERIODS.end())))
}

fn update(set: &CounterSet, counter: &Counter) -> CounterUpdate {
    CounterUpdate {
        counter_set_id: set.id.clone(),
        counter_id: counter.id,
        value: counter.value,
    }
}

/// Changes the counter with an ID of the set that a controller chose.
fn edit_counter(
    object: &dyn Object,
    of: Of,
    id: ID16,
    edit: impl Fn(&mut Counter),
) -> Result<(), Status> {
    let mut result = Err(Status::ParameterOutOfRange);
    edit_each_set(object, |this, set| {
        let counter = set.counters.iter_mut().find(|counter| counter.id == id);
        if let Some(counter) = counter.filter(|_| this == of) {
            edit(counter);
            result = Ok(());
        }
    });
    result
}

impl Inner {
    fn notifier<R>(&self, ono: ONo, look: impl FnOnce(&CounterNotifier) -> R) -> Option<R> {
        self.object(ono)?.cast::<CounterNotifier>().map(look)
    }

    /// Has `recount` bring an object's counters up to date, whenever that is wanted.
    pub(crate) fn on_recount(&self, owner: ONo, recount: impl Fn(&dyn Object) + 'static) {
        let recount = Recount(Rc::new(recount));
        self.counting.recounts.borrow_mut().insert(owner, recount);
        self.filter_changed();
    }

    fn recount(&self, owner: ONo) {
        let recount = self.counting.recounts.borrow().get(&owner).cloned();
        if let (Some(Recount(recount)), Some(object)) = (recount, self.object(owner)) {
            recount(&*object);
        }
    }

    /// Recounts if a command is to do with an application's counters.
    pub(crate) fn recount_before(&self, object: &dyn Object, method: (u16, u16)) {
        // GetEndpointCounterSets to ResetEndpointCounterSet
        let is_counting = method.0 == 3 && (34..=39).contains(&method.1);
        if is_counting && object.cast::<MediaTransportApplication>().is_some() {
            self.recount(object.root().ono());
        }
    }

    /// Those whose counters have a notifier attached that `is_wanted`, and are to be recounted.
    fn uncounted(&self, is_wanted: impl Fn(ONo) -> bool) -> Vec<ONo> {
        let told = self.counting.told.borrow();
        let recounts = self.counting.recounts.borrow();
        let is_attached = |owner: &&ONo| {
            let attached = told.get(owner);
            attached.is_some_and(|told| told.keys().any(|&(notifier, ..)| is_wanted(notifier)))
        };
        recounts.keys().filter(is_attached).copied().collect()
    }

    /// Refuses what may not be set, or returns what is to be set instead.
    pub(crate) fn admit_counting(
        &self,
        object: &dyn Object,
        method: (u16, u16),
        parameters: Parameters<'_>,
    ) -> Result<Option<Vec<u8>>, Status> {
        // SetFilterParameters
        if object.cast::<CounterNotifier>().is_some() && method == (3, 3) {
            let filter: CounterNotifierFilterParameters = parameters.read(1)?;
            if filter.period != 0.0 && !PERIODS.contains(&filter.period) {
                return Err(Status::ParameterOutOfRange);
            }
        }
        // SetCounterSet
        let Some(agent) = object
            .cast::<CounterSetAgent>()
            .filter(|_| method == (3, 2))
        else {
            return Ok(None);
        };
        let mut set: CounterSet = parameters.read(1)?;
        let mut ids = BTreeSet::new();
        for counter in &mut set.counters {
            // a role that starts so is AES70's to give
            let is_reserved = counter.role.to_lowercase().starts_with("oca");
            if is_reserved || !ids.insert(counter.id) {
                return Err(Status::ParameterOutOfRange);
            }
            let mut notifiers = BTreeSet::new();
            counter.notifiers.retain(|ono| notifiers.insert(*ono));
            for ono in notifiers {
                self.notifier(ono, |_| ())
                    .ok_or(Status::ParameterOutOfRange)?;
            }
        }
        if ids.len() > MAX_COUNTERS {
            return Err(Status::ParameterOutOfRange);
        }
        // which set it is does not change
        set.id = agent.counter_set.borrow().id.clone();
        Ok(Some(blob(&set)))
    }

    pub(crate) fn attach_notifier(
        &self,
        object: &dyn Object,
        of: Of,
        counter: ID16,
        ono: ONo,
    ) -> Result<(), Status> {
        self.notifier(ono, |_| ())
            .ok_or(Status::ParameterOutOfRange)?;
        edit_counter(object, of, counter, |counter| {
            if !counter.notifiers.contains(&ono) {
                counter.notifiers.push(ono);
            }
        })?;
        self.counters_changed(object);
        self.filter_changed();
        Ok(())
    }

    pub(crate) fn detach_notifier(
        &self,
        object: &dyn Object,
        of: Of,
        counter: ID16,
        ono: ONo,
    ) -> Result<(), Status> {
        edit_counter(object, of, counter, |counter| {
            counter.notifiers.retain(|other| *other != ono)
        })?;
        self.counters_changed(object);
        Ok(())
    }

    /// Resets one counter, or all, of the sets that are chosen. Notifiers tell of that
    /// whatever their filters.
    pub(crate) fn reset_counters(
        &self,
        object: &dyn Object,
        is_chosen: impl Fn(Of) -> bool,
        id: Option<ID16>,
    ) -> Result<(), Status> {
        let mut is_found = false;
        let mut updates = Updates::new();
        let mut all_told = self.counting.told.borrow_mut();
        let mut told = all_told.get_mut(&object.root().ono());
        edit_each_set(object, |of, set| {
            if !is_chosen(of) {
                return;
            }
            is_found |= id.is_none();
            for index in 0..set.counters.len() {
                let counter = &mut set.counters[index];
                if id.is_some_and(|id| id != counter.id) {
                    continue;
                }
                is_found = true;
                counter.value = counter.initial_value;
                let counter = &set.counters[index];
                for &notifier in &counter.notifiers {
                    let attachment = (notifier, set.id.clone(), counter.id);
                    if let Some(last) = told.as_mut().and_then(|told| told.get_mut(&attachment)) {
                        *last = counter.value;
                        let updates = updates.entry(notifier).or_default();
                        updates.push(update(set, counter));
                    }
                }
            }
        });
        drop(all_told);
        self.tell(updates);
        is_found.then_some(()).ok_or(Status::ParameterOutOfRange)
    }

    /// Has notifiers tell of an object's counters that have gone far enough since they last
    /// did.
    pub(crate) fn counters_changed(&self, object: &dyn Object) {
        name_sets(object);
        let owner = object.root().ono();
        let told = self.counting.told.borrow_mut().remove(&owner);
        let mut told = told.unwrap_or_default();
        let mut attached = BTreeMap::new();
        let mut updates = Updates::new();
        each_set(object, |set| {
            for counter in &set.counters {
                for &notifier in &counter.notifiers {
                    let attachment = (notifier, set.id.clone(), counter.id);
                    let filter = self.notifier(notifier, |n| n.filter_parameters.get());
                    let Some(filter) = filter.filter(|_| !attached.contains_key(&attachment))
                    else {
                        continue;
                    };
                    let value = counter.value;
                    let mut last = told.remove(&attachment).unwrap_or(value);
                    let is_due =
                        filter.count_delta > 0 && value.abs_diff(last) >= filter.count_delta;
                    if is_due && passes(&filter, value) {
                        let updates = updates.entry(notifier).or_default();
                        updates.push(update(set, counter));
                        last = value;
                    }
                    attached.insert(attachment, last);
                }
            }
        });
        if !attached.is_empty() {
            self.counting.told.borrow_mut().insert(owner, attached);
        }
        self.tell(updates);
    }

    /// Has a notifier tell of all its counters that pass its threshold.
    fn tell_of_all(&self, ono: ONo) {
        let Some(filter) = self.notifier(ono, |n| n.filter_parameters.get()) else {
            return;
        };
        for owner in self.uncounted(|notifier| notifier == ono) {
            self.recount(owner);
        }
        let mut updates = Vec::new();
        for (owner, told) in &mut *self.counting.told.borrow_mut() {
            let Some(object) = self.object(*owner) else {
                continue;
            };
            each_set(&*object, |set| {
                for counter in &set.counters {
                    let last = told.get_mut(&(ono, set.id.clone(), counter.id));
                    if let Some(last) = last.filter(|_| passes(&filter, counter.value)) {
                        *last = counter.value;
                        updates.push(update(set, counter));
                    }
                }
            });
        }
        if !updates.is_empty() {
            self.tell([(ono, updates)].into());
        }
    }

    fn tell(&self, updates: Updates) {
        for (ono, updates) in updates {
            let data = CounterUpdateEventData { updates };
            self.notifier(ono, |notifier| notifier.counter_update.emit(&data));
            let mut last_updates = self.counting.last_updates.borrow_mut();
            last_updates.insert(ono, data.updates);
        }
    }

    pub(crate) fn last_update(&self, notifier: ONo) -> Vec<CounterUpdate> {
        let last_updates = self.counting.last_updates.borrow();
        last_updates.get(&notifier).cloned().unwrap_or_default()
    }

    pub(crate) fn filter_changed(&self) {
        self.counting.filters_changed.set();
    }

    /// Takes note of an object that has just been added. Counters may already name a
    /// notifier that is.
    pub(crate) fn start_counting(&self, object: &dyn Object) {
        self.counters_changed(object);
        if object.cast::<CounterNotifier>().is_some() {
            for owner in self.all_objects() {
                self.counters_changed(&*owner);
            }
            self.filter_changed();
        }
    }

    pub(crate) fn stop_counting(&self, ono: ONo) {
        self.counting.recounts.borrow_mut().remove(&ono);
        self.counting.last_updates.borrow_mut().remove(&ono);
        self.counting.told.borrow_mut().retain(|owner, told| {
            told.retain(|(notifier, ..), _| *notifier != ono);
            *owner != ono && !told.is_empty()
        });
    }

    /// Has notifiers tell of their counters every so often, as their filters say, or once they
    /// have gone far enough, where the device has to be asked how far that is. Each session runs
    /// this, but one at a time does so: with none, there is nobody to tell.
    pub(crate) async fn keep_time(&self, clock: &impl Clock) -> Infallible {
        let place = self.counting.timekeepers.join();
        place.turn().await;
        // how often each is due, and when it next is
        let mut due: BTreeMap<ONo, (Duration, Duration)> = BTreeMap::new();
        let mut next_look = Duration::ZERO;
        loop {
            let now = clock.now();
            let has_delta = |filter: &CounterNotifierFilterParameters| filter.count_delta > 0;
            let watched = self.uncounted(|notifier| {
                let watches = self.notifier(notifier, |n| has_delta(&n.filter_parameters.borrow()));
                watches == Some(true)
            });
            if next_look <= now {
                watched.iter().for_each(|&owner| self.recount(owner));
                next_look = now + LOOK_EVERY;
            }
            let mut next_due = BTreeMap::new();
            for object in self.all_objects() {
                let ono = object.root().ono();
                let Some(period) = object.cast::<CounterNotifier>().and_then(period) else {
                    continue;
                };
                let known = due.get(&ono).filter(|(known, _)| *known == period);
                let mut next = known.map_or(now + period, |(_, next)| *next);
                if next <= now {
                    self.tell_of_all(ono);
                    // those missed are not made up for
                    next = (next + period).max(now);
                }
                next_due.insert(ono, (period, next));
            }
            due = next_due;
            let look = (!watched.is_empty()).then_some(next_look);
            let next = due.values().map(|(_, next)| *next).chain(look).min();
            let wait = pin!(async {
                match next {
                    // no longer than a clock already has to be able to
                    Some(next) => {
                        let longest = self.config.max_heartbeat;
                        clock.sleep(next.saturating_sub(now).min(longest)).await
                    }
                    None => pending().await,
                }
            });
            select(wait, pin!(self.counting.filters_changed.wait())).await;
        }
    }
}
