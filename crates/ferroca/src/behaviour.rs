//! The methods the library answers itself, unless the device does: those that concern the
//! object tree, subscriptions, and items of a property that is a collection.
//!
//! Methods are numbered as in AES70-2: how deep in the class tree the class is that has it, and
//! which of that class's it is. Comments give their names there.

use crate::access::Controller;
use crate::classes::{
    Agent, Block, CounterNotifier, CounterSetAgent, MediaClock3, MediaTransportApplication,
    MediaTransportSessionAgent, NetworkApplication, NetworkInterface, SubscriptionManager, Switch,
    TimeSource, Worker,
};
use crate::device::{Inner, Subscriber, Subscription};
use crate::object::{Access, Object, Root};
use crate::slots::{Property, Reply};
use crate::types::{
    ActionObjectSearchResult, ActionObjectSearchResultFlags as Flags, BlockMember, ClassID, Event,
    EventID, MediaStreamEndpointID, Method, NetworkAddress, NotificationDeliveryMode, ONo, Port,
    PortClockMapEntry, PortID, PropertyChangeType, PropertyID, Status, StringComparisonType,
    SubscriptionManagerState,
};
use crate::wire::{Decode, Encode, Parameters};
use alloc::{collections::BTreeMap, rc::Rc, string::String, vec::Vec};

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
    controller: &Controller,
    object: &dyn Object,
    method: (u16, u16),
    parameters: Parameters<'_>,
) -> Option<Answer> {
    // GetPath, which is a worker's 13th method and the others' 4th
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
        // those of its ports, GetPortName to DeletePortClockMapEntry
        let method = match method.1 {
            6 => PortMethod::GetName,
            7 => PortMethod::SetName,
            16 => PortMethod::GetClock,
            17 => PortMethod::SetClock,
            18 => PortMethod::DeleteClock,
            _ => return None,
        };
        return Some(port(
            &worker.ports,
            &worker.port_clock_map,
            method,
            parameters,
        ));
    }
    if let Some(answer) = counting(device, object, method, parameters) {
        return Some(answer);
    }
    if let (Some(application), 3) = (object.cast::<MediaTransportApplication>(), method.0) {
        return media_transport(device, application, method.1, parameters);
    }
    if let (Some(agent), 3) = (object.cast::<MediaTransportSessionAgent>(), method.0) {
        return transport_session(agent, method.1, parameters);
    }
    if let Some(block) = object.cast::<Block>() {
        return search(device, block, method, parameters);
    }
    if let Some(switch) = object.cast::<Switch>() {
        return position(switch, method, parameters);
    }
    if let Some(manager) = object.cast::<SubscriptionManager>() {
        return subscribe(device, controller, manager, method, parameters);
    }
    None
}

/// Answers what is asked of counters, wherever they are.
fn counting(
    device: &Inner,
    object: &dyn Object,
    method: (u16, u16),
    parameters: Parameters<'_>,
) -> Option<Answer> {
    if object.cast::<CounterNotifier>().is_some() {
        // GetLastUpdate
        return (method == (3, 1)).then(|| {
            parameters.read::<()>(0)?;
            Reply::new(1, &device.last_update(object.root().ono()))
        });
    }
    if object.cast::<MediaTransportApplication>().is_some() && method.0 == 3 {
        let result = match method.1 {
            // AttachEndpointCounterNotifier
            37 => parameters
                .read(3)
                .and_then(|(of, id, ono)| device.attach_notifier(object, Some(of), id, ono)),
            // DetachEndpointCounterNotifier
            38 => parameters
                .read(3)
                .and_then(|(of, id, ono)| device.detach_notifier(object, Some(of), id, ono)),
            // ResetEndpointCounterSet, where zero is every endpoint, or every counter
            39 => parameters.read(2).and_then(|(wanted, id): (u32, u16)| {
                let is_chosen = |of: Option<u32>| of.is_some_and(|of| wanted == 0 || of == wanted);
                device.reset_counters(object, is_chosen, (id != 0).then_some(id))
            }),
            _ => return None,
        };
        return Some(result.and(DONE));
    }

    // the same methods, though numbered from elsewhere, which is where GetCounter is, and only the
    // agent resets just one
    let (set, get) = if let Some(interface) = object.cast::<NetworkInterface>() {
        (&interface.counter_set, (2, 21))
    } else if let Some(application) = object.cast::<NetworkApplication>() {
        (&application.counter_set, (2, 11))
    } else {
        let agent = object.cast::<CounterSetAgent>()?;
        (&agent.counter_set, (3, 3))
    };
    if method.0 != get.0 {
        return None;
    }
    let is_own = |of: Option<u32>| of.is_none();
    let result = match method.1.checked_sub(get.1)? {
        // GetCounter
        0 => {
            return Some(parameters.read(1).and_then(|id: u16| {
                let set = set.borrow();
                let counter = set.counters.iter().find(|counter| counter.id == id);
                Reply::new(1, counter.ok_or(Status::ParameterOutOfRange)?)
            }));
        }
        // AttachCounterNotifier
        1 => parameters
            .read(2)
            .and_then(|(id, ono)| device.attach_notifier(object, None, id, ono)),
        // DetachCounterNotifier
        2 => parameters
            .read(2)
            .and_then(|(id, ono)| device.detach_notifier(object, None, id, ono)),
        // ResetCounters, or an agent's ResetCounterSet
        3 => parameters
            .read(0)
            .and_then(|()| device.reset_counters(object, is_own, None)),
        // ResetCounter
        4 if get.0 == 3 => parameters
            .read(1)
            .and_then(|id| device.reset_counters(object, is_own, Some(id))),
        _ => return None,
    };
    Some(result.and(DONE))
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
        // GetPositionName
        (4, 3) => parameters
            .read(1)
            .and_then(|index| get_item(&switch.position_names, index)),
        // SetPositionName
        (4, 4) => parameters
            .read(2)
            .and_then(|(index, name)| set_item(&switch.position_names, index, name)),
        // GetPositionEnableFlag
        (4, 7) => parameters
            .read(1)
            .and_then(|index| get_item(&switch.position_enable_flags, index)),
        // SetPositionEnableFlag
        (4, 8) => parameters
            .read(2)
            .and_then(|(index, on)| set_item(&switch.position_enable_flags, index, on)),
        _ => return None,
    })
}

/// What a controller may do with one of an object's ports, or the clock it runs from.
enum PortMethod {
    GetName,
    SetName,
    GetClock,
    SetClock,
    DeleteClock,
}

fn port(
    ports: &Property<Vec<Port>>,
    clocks: &Property<BTreeMap<PortID, PortClockMapEntry>>,
    method: PortMethod,
    parameters: Parameters<'_>,
) -> Answer {
    let find = |id: PortID| {
        ports
            .borrow()
            .iter()
            .position(|port| port.id == id)
            .ok_or(Status::ParameterOutOfRange)
    };
    match method {
        PortMethod::GetName => {
            let index = find(parameters.read(1)?)?;
            Reply::new(1, &ports.borrow()[index].role)
        }
        PortMethod::SetName => {
            let (id, name) = parameters.read(2)?;
            let index = find(id)?;
            ports.update(PropertyChangeType::ItemChanged, |ports| {
                ports[index].role = name
            });
            DONE
        }
        PortMethod::GetClock => get_entry(clocks, parameters),
        PortMethod::SetClock => {
            let (id, entry): (PortID, PortClockMapEntry) = parameters.read(2)?;
            find(id)?;
            let change = match clocks.borrow().contains_key(&id) {
                true => PropertyChangeType::ItemChanged,
                false => PropertyChangeType::ItemAdded,
            };
            clocks.update(change, |map| map.insert(id, entry));
            DONE
        }
        PortMethod::DeleteClock => {
            let id: PortID = parameters.read(1)?;
            if !clocks.borrow().contains_key(&id) {
                return Err(Status::ParameterOutOfRange);
            }
            clocks.update(PropertyChangeType::ItemDeleted, |map| map.remove(&id));
            DONE
        }
    }
}

/// Reads the entry of a map that has the key a controller gives.
fn get_entry<K, V>(map: &Property<BTreeMap<K, V>>, parameters: Parameters<'_>) -> Answer
where
    K: Encode + Decode + Clone + Ord + 'static,
    V: Encode + Decode + Clone + PartialEq + 'static,
{
    let map = map.borrow();
    let entry = map.get(&parameters.read(1)?);
    Reply::new(1, entry.ok_or(Status::ParameterOutOfRange)?)
}

/// Reads the item of a list that has the ID a controller gives.
fn get_by_id<T, I>(list: &Property<Vec<T>>, id: fn(&T) -> I, parameters: Parameters<'_>) -> Answer
where
    T: Encode + Decode + Clone + PartialEq + 'static,
    I: Decode + PartialEq,
{
    let wanted: I = parameters.read(1)?;
    let list = list.borrow();
    let item = list.iter().find(|item| id(item) == wanted);
    Reply::new(1, item.ok_or(Status::ParameterOutOfRange)?)
}

fn media_transport(
    device: &Inner,
    application: &MediaTransportApplication,
    method: u16,
    parameters: Parameters<'_>,
) -> Option<Answer> {
    let endpoints = &application.endpoints;
    // those of its ports, GetPortName to GetPortClockMapEntry
    let port_method = match method {
        4 => Some(PortMethod::GetName),
        5 => Some(PortMethod::SetName),
        8 => Some(PortMethod::SetClock),
        9 => Some(PortMethod::DeleteClock),
        10 => Some(PortMethod::GetClock),
        _ => None,
    };
    if let Some(method) = port_method {
        let clocks = &application.port_clock_map;
        return Some(port(&application.ports, clocks, method, parameters));
    }
    Some(match method {
        // GetMaxEndpointCounts
        11 => parameters.read(0).and_then(|()| {
            let (outputs, inputs) = (
                &application.max_output_endpoints,
                &application.max_input_endpoints,
            );
            Reply::new(2, &(outputs.get(), inputs.get()))
        }),
        // GetMediaStreamModeCapability
        17 => get_by_id(
            &application.media_stream_mode_capabilities,
            |capability| capability.id,
            parameters,
        ),
        // GetEndpoint
        22 => get_by_id(endpoints, |endpoint| endpoint.id_internal, parameters),
        // GetEndpointStatus
        24 => get_entry(&application.endpoint_statuses, parameters),
        // SetEndpointUserLabel
        28 => parameters
            .read(2)
            .and_then(|(id, label): (MediaStreamEndpointID, String)| {
                let index = endpoints.borrow().iter().position(|e| e.id_internal == id);
                let index = index.ok_or(Status::ParameterOutOfRange)?;
                endpoints.update(PropertyChangeType::ItemChanged, |all| {
                    all[index].user_label = label
                });
                DONE
            }),
        // GetEndpointTimeSource
        32 => parameters.read(1).and_then(|id: MediaStreamEndpointID| {
            let endpoints = endpoints.borrow();
            let endpoint = endpoints.iter().find(|e| e.id_internal == id);
            let clock_ono = endpoint.ok_or(Status::ParameterOutOfRange)?.clock_ono;
            // there may not be a clock, nor anything that it goes by
            let clock = device.object(clock_ono).ok_or(Status::InvalidRequest)?;
            let clock = clock.cast::<MediaClock3>().ok_or(Status::InvalidRequest)?;
            let source = device.object(clock.time_source_ono.get());
            let source = source.ok_or(Status::InvalidRequest)?;
            let source = source.cast::<TimeSource>().ok_or(Status::InvalidRequest)?;
            let reference = (source.reference_type.get(), source.reference_id.get());
            Reply::new(2, &reference)
        }),
        // GetEndpointCounterSet
        35 => get_entry(&application.endpoint_counter_sets, parameters),
        // GetEndpointCounter
        36 => parameters.read(2).and_then(|(endpoint, id): (_, u16)| {
            let sets = application.endpoint_counter_sets.borrow();
            let counters = sets.get(&endpoint).map(|set| &set.counters);
            let counter = counters.and_then(|all| all.iter().find(|counter| counter.id == id));
            Reply::new(1, counter.ok_or(Status::ParameterOutOfRange)?)
        }),
        _ => return None,
    })
}

fn transport_session(
    agent: &MediaTransportSessionAgent,
    method: u16,
    parameters: Parameters<'_>,
) -> Option<Answer> {
    Some(match method {
        // GetSession
        3 => get_by_id(&agent.sessions, |session| session.id_internal, parameters),
        // GetSessionStatus
        12 => get_entry(&agent.session_statuses, parameters),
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
        // GetActionObjectsRecursive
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
        // FindActionObjectsByRole
        (3, 17) => find(false, role),
        // FindActionObjectsByRoleRecursive
        (3, 18) => find(true, role),
        // FindActionObjectsByLabelRecursive
        (3, 19) => find(true, label),
        // FindActionObjectsByRolePath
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

/// Whether a method only adds or removes a subscription of the controller's own.
pub(crate) fn is_subscribing(object: &dyn Object, method: (u16, u16)) -> bool {
    // all but Disable- and ReEnableNotifications, and GetMaximumSubscriberContextLength
    object.cast::<SubscriptionManager>().is_some() && matches!(method, (3, 1 | 2 | 5 | 6 | 8..=15))
}

fn subscribe(
    device: &Inner,
    controller: &Controller,
    manager: &SubscriptionManager,
    method: (u16, u16),
    parameters: Parameters<'_>,
) -> Option<Answer> {
    type Delivery = (NotificationDeliveryMode, NetworkAddress);
    let changed = Root::PROPERTY_CHANGED;
    let ev1 = |method, context| Subscriber::Ev1 { method, context };
    let new = |event: EventID, property, subscriber| Subscription {
        session: controller.session,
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
    let read_ev2_list = || {
        let (events, mode, _): (Vec<Event>, NotificationDeliveryMode, NetworkAddress) =
            parameters.read(3)?;
        let one = |e: Event| (e.emitter_ono, new(e.event_id, None, Subscriber::Ev2));
        Ok((events.into_iter().map(one).collect::<Vec<_>>(), mode))
    };
    // an emitter and a property for each
    let read_property_ev2_list = || {
        let (emitters, properties, mode, _): (
            Vec<ONo>,
            Vec<PropertyID>,
            NotificationDeliveryMode,
            NetworkAddress,
        ) = parameters.read(4)?;
        if emitters.len() != properties.len() {
            return Err(Status::InvalidRequest);
        }
        let one = |property| new(changed, Some(property), Subscriber::Ev2);
        let all = emitters.into_iter().zip(properties.into_iter().map(one));
        Ok((all.collect::<Vec<_>>(), mode))
    };
    let add = |emitter, subscription, mode| {
        let held = held_by(device, controller);
        add(device, controller, emitter, subscription, mode, held)
    };
    Some(match method {
        // AddSubscription
        (3, 1) => parameters.read(5).and_then(
            |(event, method, context, mode, _): (
                Event,
                Method,
                Vec<u8>,
                NotificationDeliveryMode,
                NetworkAddress,
            )| {
                add(
                    event.emitter_ono,
                    new(event.event_id, None, ev1(method, context)),
                    mode,
                )
            },
        ),
        // RemoveSubscription
        (3, 2) => parameters
            .read(2)
            .and_then(|(event, method): (Event, Method)| {
                remove(
                    device,
                    event.emitter_ono,
                    &new(event.event_id, None, ev1(method, Vec::new())),
                )
            }),
        // DisableNotifications
        (3, 3) => parameters.read(0).and_then(|()| {
            // nobody would enable them again for a controller that has gone
            if !device.is_open(controller.session) {
                return Err(Status::InvalidRequest);
            }
            device.disabled_by.borrow_mut().insert(controller.session);
            manager.notifications_disabled.emit(&Default::default());
            manager.state.set(SubscriptionManagerState::EventsDisabled);
            DONE
        }),
        // ReEnableNotifications
        (3, 4) => parameters.read(0).and_then(|()| {
            device.enable_notifications();
            DONE
        }),
        // AddPropertyChangeSubscription
        (3, 5) => parameters.read(6).and_then(
            |(emitter, property, method, context, (mode, _)): (
                ONo,
                PropertyID,
                Method,
                Vec<u8>,
                Delivery,
            )| {
                add(
                    emitter,
                    new(changed, Some(property), ev1(method, context)),
                    mode,
                )
            },
        ),
        // RemovePropertyChangeSubscription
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
        // GetMaximumSubscriberContextLength
        (3, 7) => parameters
            .read(0)
            .and_then(|()| Reply::new(1, &(MAX_CONTEXT_LEN as u16))),
        // AddSubscription2
        (3, 8) => read_ev2().and_then(|(event, mode)| {
            add(
                event.emitter_ono,
                new(event.event_id, None, Subscriber::Ev2),
                mode,
            )
        }),
        // RemoveSubscription2
        (3, 9) => read_ev2().and_then(|(event, _)| {
            remove(
                device,
                event.emitter_ono,
                &new(event.event_id, None, Subscriber::Ev2),
            )
        }),
        // AddPropertyChangeSubscription2
        (3, 10) => read_property_ev2().and_then(|(emitter, property, mode)| {
            add(emitter, new(changed, Some(property), Subscriber::Ev2), mode)
        }),
        // RemovePropertyChangeSubscription2
        (3, 11) => read_property_ev2().and_then(|(emitter, property, _)| {
            remove(
                device,
                emitter,
                &new(changed, Some(property), Subscriber::Ev2),
            )
        }),
        // AddSubscription2List
        (3, 12) => read_ev2_list().and_then(|(all, mode)| add_all(device, controller, all, mode)),
        // RemoveSubscription2List
        (3, 13) => read_ev2_list().and_then(|(all, _)| remove_all(device, &all)),
        // AddPropertyChangeSubscription2List
        (3, 14) => {
            read_property_ev2_list().and_then(|(all, mode)| add_all(device, controller, all, mode))
        }
        // RemovePropertyChangeSubscription2List
        (3, 15) => read_property_ev2_list().and_then(|(all, _)| remove_all(device, &all)),
        _ => return None,
    })
}

/// How many subscriptions a controller has.
fn held_by(device: &Inner, controller: &Controller) -> usize {
    let all = device.subscriptions.borrow();
    let is_theirs = |s: &&Subscription| s.session == controller.session;
    all.values().flatten().filter(is_theirs).count()
}

/// Adds each as if by itself, and answers with a status for each.
fn add_all(
    device: &Inner,
    controller: &Controller,
    all: Vec<(ONo, Subscription)>,
    mode: NotificationDeliveryMode,
) -> Answer {
    let mut held = held_by(device, controller);
    let mut statuses = Vec::with_capacity(all.len());
    for (emitter, subscription) in all {
        let added = add(device, controller, emitter, subscription, mode, held);
        held += usize::from(added.is_ok());
        statuses.push(added.err().unwrap_or(Status::OK));
    }
    Reply::new(1, &statuses)
}

fn remove_all(device: &Inner, all: &[(ONo, Subscription)]) -> Answer {
    for (emitter, subscription) in all {
        remove(device, *emitter, subscription)?;
    }
    DONE
}

fn add(
    device: &Inner,
    controller: &Controller,
    emitter: ONo,
    subscription: Subscription,
    mode: NotificationDeliveryMode,
    held: usize,
) -> Answer {
    // there is no other way to deliver them than on the controller's own connection
    if mode != NotificationDeliveryMode::Normal {
        return Err(Status::ParameterError);
    }
    if matches!(&subscription.subscriber, Subscriber::Ev1 { context, .. } if context.len() > MAX_CONTEXT_LEN)
    {
        return Err(Status::ParameterOutOfRange);
    }
    let object = device.object(emitter).ok_or(Status::BadONo)?;
    device.check_access(controller, &*object, None, Access::Read)?;
    // a controller that has gone would never be forgotten
    if !device.is_open(subscription.session) {
        return Err(Status::InvalidRequest);
    }
    let mut all = device.subscriptions.borrow_mut();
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
