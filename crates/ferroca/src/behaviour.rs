//! The methods the library answers itself, unless the device does: those that concern the
//! object tree, subscriptions, and items of a property that is a collection.

use crate::classes::{
    Agent, Block, NetworkApplication, NetworkInterface, SubscriptionManager, Switch, Worker,
};
use crate::device::{Inner, SessionId, Subscriber, Subscription};
use crate::object::{Object, Root};
use crate::slots::{Property, Reply};
use crate::types::{
    ActionObjectSearchResult, ActionObjectSearchResultFlags as Flags, BlockMember, ClassID, Event,
    EventID, Method, NetworkAddress, NotificationDeliveryMode, ONo, ObjectListEventData,
    PortClockMapEntry, PortID, PropertyChangeType, PropertyID, Status, StringComparisonType,
    SubscriptionManagerState,
};
use crate::wire::{Decode, Encode, Parameters};
use alloc::{rc::Rc, string::String, vec::Vec};

type Answer = Result<Reply, Status>;

/// The most an EV1 subscriber may have sent back to it with each notification.
const MAX_CONTEXT_LEN: usize = 4;

const DONE: Answer = Ok(Reply {
    count: 0,
    data: Vec::new(),
});

/// Answers `method`, given as its level and index, or `None` if the library cannot.
pub(crate) fn answer(
    device: &Rc<Inner>,
    session: SessionId,
    object: &dyn Object,
    method: (u16, u16),
    parameters: Parameters<'_>,
) -> Option<Answer> {
    let has_path = object.cast::<Worker>().map(|_| 13).or_else(|| {
        let is_other = object.cast::<Agent>().is_some()
            || object.cast::<NetworkInterface>().is_some()
            || object.cast::<NetworkApplication>().is_some();
        is_other.then_some(4)
    });
    if method.0 == 2 && has_path == Some(method.1) {
        return Some(
            parameters
                .read(0)
                .and_then(|()| Reply::new(2, &path(device, object))),
        );
    }
    if let (Some(worker), 2) = (object.cast::<Worker>(), method.0) {
        return port(worker, method.1, parameters);
    }
    if let Some(block) = object.cast::<Block>() {
        return search(device, block, method, parameters);
    }
    if let Some(switch) = object.cast::<Switch>() {
        return position(switch, method, parameters);
    }
    if let Some(manager) = object.cast::<SubscriptionManager>() {
        return subscribe(device, session, manager, method, parameters);
    }
    None
}

/// An object's roles and numbers from the root block, which is left out, to itself.
fn path(device: &Inner, object: &dyn Object) -> (Vec<String>, Vec<ONo>) {
    let mut path = (Vec::new(), Vec::new());
    let mut root: &Root = object.root();
    let mut container;
    while root.container() != 0 {
        path.0.insert(0, root.role().into());
        path.1.insert(0, root.ono());
        let Some(next) = device.object(root.container()) else {
            break;
        };
        container = next;
        root = container.root();
    }
    path
}

/// Reads and changes one item of a list.
fn get_item<T: Encode + Decode + Clone + PartialEq + 'static>(
    list: &Property<Vec<T>>,
    index: u16,
) -> Answer {
    Reply::new(
        1,
        list.borrow()
            .get(usize::from(index))
            .ok_or(Status::ParameterOutOfRange)?,
    )
}

fn set_item<T: Encode + Decode + Clone + PartialEq + 'static>(
    list: &Property<Vec<T>>,
    index: u16,
    value: T,
) -> Answer {
    if usize::from(index) >= list.borrow().len() {
        return Err(Status::ParameterOutOfRange);
    }
    list.update(PropertyChangeType::ItemChanged, |items| {
        items[usize::from(index)] = value
    });
    DONE
}

fn position(switch: &Switch, method: (u16, u16), parameters: Parameters<'_>) -> Option<Answer> {
    Some(match method {
        (4, 3) => parameters
            .read(1)
            .and_then(|index| get_item(&switch.position_names, index)),
        (4, 4) => parameters
            .read(2)
            .and_then(|(index, name)| set_item(&switch.position_names, index, name)),
        (4, 7) => parameters
            .read(1)
            .and_then(|index| get_item(&switch.position_enable_flags, index)),
        (4, 8) => parameters
            .read(2)
            .and_then(|(index, on)| set_item(&switch.position_enable_flags, index, on)),
        _ => return None,
    })
}

fn port(worker: &Worker, method: u16, parameters: Parameters<'_>) -> Option<Answer> {
    let find = |id: PortID| {
        worker
            .ports
            .borrow()
            .iter()
            .position(|port| port.id == id)
            .ok_or(Status::ParameterOutOfRange)
    };
    let clocks = &worker.port_clock_map;
    Some(match method {
        6 => parameters
            .read(1)
            .and_then(find)
            .and_then(|index| Reply::new(1, &worker.ports.borrow()[index].role)),
        7 => parameters.read(2).and_then(|(id, name)| {
            let index = find(id)?;
            worker
                .ports
                .update(PropertyChangeType::ItemChanged, |ports| {
                    ports[index].role = name
                });
            DONE
        }),
        16 => parameters.read(1).and_then(|id: PortID| {
            Reply::new(
                1,
                clocks
                    .borrow()
                    .get(&id)
                    .ok_or(Status::ParameterOutOfRange)?,
            )
        }),
        17 => parameters
            .read(2)
            .and_then(|(id, entry): (PortID, PortClockMapEntry)| {
                find(id)?;
                let change = match clocks.borrow().contains_key(&id) {
                    true => PropertyChangeType::ItemChanged,
                    false => PropertyChangeType::ItemAdded,
                };
                clocks.update(change, |map| map.insert(id, entry));
                DONE
            }),
        18 => parameters.read(1).and_then(|id: PortID| {
            if !clocks.borrow().contains_key(&id) {
                return Err(Status::ParameterOutOfRange);
            }
            clocks.update(PropertyChangeType::ItemDeleted, |map| map.remove(&id));
            DONE
        }),
        _ => return None,
    })
}

/// Calls `visit` with everything in `block`, and in the blocks within it if `recursive`,
/// each before what is in it.
fn walk(device: &Inner, block: &Block, recursive: bool, visit: &mut dyn FnMut(&dyn Object)) {
    let members: Vec<ONo> = block
        .action_objects
        .borrow()
        .iter()
        .map(|member| member.ono)
        .collect();
    for object in members.into_iter().filter_map(|ono| device.object(ono)) {
        visit(&*object);
        if let (true, Some(inner)) = (recursive, object.cast::<Block>()) {
            walk(device, inner, true, visit);
        }
    }
}

fn label(object: &dyn Object) -> Option<String> {
    let label = object
        .cast::<Worker>()
        .map(|o| &o.label)
        .or(object.cast::<Agent>().map(|o| &o.label));
    let label = label.or(object.cast::<NetworkInterface>().map(|o| &o.label));
    label
        .or(object.cast::<NetworkApplication>().map(|o| &o.label))
        .map(Property::get)
}

fn matches(how: StringComparisonType, text: &str, wanted: &str) -> bool {
    use StringComparisonType::*;
    match how {
        Exact => text == wanted,
        Substring => text.starts_with(wanted),
        Contains => text.contains(wanted),
        ExactCaseInsensitive => text.to_lowercase() == wanted.to_lowercase(),
        SubstringCaseInsensitive => text.to_lowercase().starts_with(&wanted.to_lowercase()),
        ContainsCaseInsensitive => text.to_lowercase().contains(&wanted.to_lowercase()),
    }
}

/// What a search says of an object: only what the flags ask for.
fn result(device: &Inner, object: &dyn Object, flags: Flags) -> ActionObjectSearchResult {
    let identification = object.identification();
    ActionObjectSearchResult {
        ono: flags.contains(Flags::ONO).then_some(identification.ono),
        class_identification: flags
            .contains(Flags::CLASS_IDENTIFICATION)
            .then_some(identification.class_identification),
        container_path: flags.contains(Flags::CONTAINER_PATH).then(|| {
            let mut path = path(device, object).1;
            path.pop();
            path
        }),
        role: flags
            .contains(Flags::ROLE)
            .then(|| object.root().role().into()),
        label: flags
            .contains(Flags::LABEL)
            .then(|| label(object).unwrap_or_default()),
    }
}

fn search(
    device: &Inner,
    block: &Block,
    method: (u16, u16),
    parameters: Parameters<'_>,
) -> Option<Answer> {
    let find = |recursive: bool, text: fn(&dyn Object) -> Option<String>| {
        let (wanted, how, class, flags) =
            parameters.read::<(String, StringComparisonType, ClassID, Flags)>(4)?;
        let mut found = Vec::new();
        walk(device, block, recursive, &mut |object| {
            if object.class().id.is_a(&class)
                && text(object).is_some_and(|text| matches(how, &text, &wanted))
            {
                found.push(result(device, object, flags));
            }
        });
        Reply::new(1, &found)
    };
    let role = |object: &dyn Object| Some(String::from(object.root().role()));
    Some(match method {
        (3, 6) => parameters.read(0).and_then(|()| {
            let mut members = Vec::new();
            walk(device, block, true, &mut |object| {
                members.push(BlockMember {
                    member_object_identification: object.identification(),
                    container_object_number: object.root().container(),
                });
            });
            Reply::new(1, &members)
        }),
        (3, 17) => find(false, role),
        (3, 18) => find(true, role),
        (3, 19) => find(true, label),
        (3, 20) => parameters
            .read(2)
            .and_then(|(wanted, flags): (Vec<String>, Flags)| {
                let base = path(device, block).0.len();
                let mut found = Vec::new();
                walk(device, block, true, &mut |object| {
                    if path(device, object).0[base..] == wanted {
                        found.push(result(device, object, flags));
                    }
                });
                Reply::new(1, &found)
            }),
        _ => return None,
    })
}

fn subscribe(
    device: &Inner,
    session: SessionId,
    manager: &SubscriptionManager,
    method: (u16, u16),
    parameters: Parameters<'_>,
) -> Option<Answer> {
    type Delivery = (NotificationDeliveryMode, NetworkAddress);
    let changed = Root::PROPERTY_CHANGED;
    let ev1 = |method, context| Subscriber::Ev1 { method, context };
    let new = |event: EventID, property, subscriber| Subscription {
        session,
        event,
        property,
        subscriber,
    };
    let read_ev2 = || {
        let (event, mode, _): (Event, NotificationDeliveryMode, NetworkAddress) =
            parameters.read(3)?;
        Ok((event, mode))
    };
    let read_property_ev2 = || {
        let (emitter, property, mode, _): (
            ONo,
            PropertyID,
            NotificationDeliveryMode,
            NetworkAddress,
        ) = parameters.read(4)?;
        Ok((emitter, property, mode))
    };
    Some(match method {
        (3, 1) => parameters.read(5).and_then(
            |(event, method, context, mode, _): (
                Event,
                Method,
                Vec<u8>,
                NotificationDeliveryMode,
                NetworkAddress,
            )| {
                add(
                    device,
                    event.emitter_ono,
                    new(event.event_id, None, ev1(method, context)),
                    mode,
                )
            },
        ),
        (3, 2) => parameters
            .read(2)
            .and_then(|(event, method): (Event, Method)| {
                remove(
                    device,
                    event.emitter_ono,
                    &new(event.event_id, None, ev1(method, Vec::new())),
                )
            }),
        (3, 3) => parameters.read(0).and_then(|()| {
            manager.notifications_disabled.emit(&Default::default());
            manager.state.set(SubscriptionManagerState::EventsDisabled);
            DONE
        }),
        (3, 4) => parameters.read(0).and_then(|()| {
            manager.state.set(SubscriptionManagerState::Normal);
            let object_list = device.unannounced.take().into_iter().collect();
            manager
                .synchronize_state
                .emit(&ObjectListEventData { object_list });
            DONE
        }),
        (3, 5) => parameters.read(6).and_then(
            |(emitter, property, method, context, (mode, _)): (
                ONo,
                PropertyID,
                Method,
                Vec<u8>,
                Delivery,
            )| {
                add(
                    device,
                    emitter,
                    new(changed, Some(property), ev1(method, context)),
                    mode,
                )
            },
        ),
        (3, 6) => {
            parameters
                .read(3)
                .and_then(|(emitter, property, method): (ONo, PropertyID, Method)| {
                    remove(
                        device,
                        emitter,
                        &new(changed, Some(property), ev1(method, Vec::new())),
                    )
                })
        }
        (3, 7) => parameters
            .read(0)
            .and_then(|()| Reply::new(1, &(MAX_CONTEXT_LEN as u16))),
        (3, 8) => read_ev2().and_then(|(event, mode)| {
            add(
                device,
                event.emitter_ono,
                new(event.event_id, None, Subscriber::Ev2),
                mode,
            )
        }),
        (3, 9) => read_ev2().and_then(|(event, _)| {
            remove(
                device,
                event.emitter_ono,
                &new(event.event_id, None, Subscriber::Ev2),
            )
        }),
        (3, 10) => read_property_ev2().and_then(|(emitter, property, mode)| {
            add(
                device,
                emitter,
                new(changed, Some(property), Subscriber::Ev2),
                mode,
            )
        }),
        (3, 11) => read_property_ev2().and_then(|(emitter, property, _)| {
            remove(
                device,
                emitter,
                &new(changed, Some(property), Subscriber::Ev2),
            )
        }),
        _ => return None,
    })
}

fn add(
    device: &Inner,
    emitter: ONo,
    subscription: Subscription,
    mode: NotificationDeliveryMode,
) -> Answer {
    // there is no other way to deliver them than on the controller's own connection
    if mode != NotificationDeliveryMode::Normal {
        return Err(Status::ParameterError);
    }
    if matches!(&subscription.subscriber, Subscriber::Ev1 { context, .. } if context.len() > MAX_CONTEXT_LEN)
    {
        return Err(Status::ParameterOutOfRange);
    }
    if device.object(emitter).is_none() {
        return Err(Status::BadONo);
    }
    // a controller that has gone would never be forgotten
    if !device.is_open(subscription.session) {
        return Err(Status::InvalidRequest);
    }
    let mut all = device.subscriptions.borrow_mut();
    let held = all
        .values()
        .flatten()
        .filter(|s| s.session == subscription.session)
        .count();
    if held >= device.config.max_subscriptions_per_controller {
        return Err(Status::OutOfMemory);
    }
    let to_emitter = all.entry(emitter).or_default();
    if to_emitter.iter().any(|s| s.is_same(&subscription)) {
        return Err(Status::InvalidRequest);
    }
    to_emitter.push(subscription);
    DONE
}

fn remove(device: &Inner, emitter: ONo, subscription: &Subscription) -> Answer {
    let mut all = device.subscriptions.borrow_mut();
    if let Some(to_emitter) = all.get_mut(&emitter) {
        to_emitter.retain(|s| !s.is_same(subscription));
        if to_emitter.is_empty() {
            all.remove(&emitter);
        }
    }
    DONE
}
