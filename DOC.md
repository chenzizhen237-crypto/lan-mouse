# General Software Architecture

## Events

Each instance of lan-mouse can emit and receive events, where
an event is either a mouse or keyboard event for now.

The general Architecture is shown in the following flow chart:
```mermaid
graph TD
    A[Wayland Backend] -->|WaylandEvent| D{Input}
    B[X11 Backend] -->|X11Event| D{Input}
    C[Windows Backend] -->|WindowsEvent| D{Input}
    D -->|Abstract Event| E[Emitter]
    E -->|Udp Event| F[Receiver]
    F -->|Abstract Event| G{Dispatcher}
    G -->|Wayland Event| H[Wayland Backend]
    G -->|X11 Event| I[X11 Backend]
    G -->|Windows Event| J[Windows Backend]
```

### Input
The input component is responsible for translating inputs from a given backend
to a standardized format and passing them to the event emitter.

### Emitter
The event emitter serializes events and sends them over the network
to the correct client.

### Receiver
The receiver receives events over the network and deserializes them into
the standardized event format.

### Dispatcher
The dispatcher component takes events from the event receiver and passes them
to the correct backend corresponding to the type of client.


## Requests

// TODO this currently works differently

Aside from events, requests can be sent via a simple protocol.
For this, a simple tcp server is listening on the same port as the udp
event receiver and accepts requests for connecting to a device or to
request the keymap of a device.

```mermaid
sequenceDiagram
    Alice->>+Bob: Request Connection (secret)
    Bob-->>-Alice: Ack (Keyboard Layout)
```

## Problems
The general Idea is to have a bidirectional connection by default, meaning
any connected device can not only receive events but also send events back.

This way when connecting e.g. a PC to a Laptop, either device can be used
to control the other.

It needs to be ensured, that whenever a device is controlled the controlled
device does not transmit the events back to the original sender.
Otherwise events are multiplied and either one of the instances crashes.

To keep the implementation of input backends simple this needs to be handled
on the server level.

## Device State - Active and Inactive
To solve this problem, each device can be in exactly two states:

Either events are sent or received.

This ensures that
- a) Events can never result in a feedback loop.
- b) As soon as a virtual input enters another client, lan-mouse will stop receiving events,
which ensures clients can only be controlled directly and not indirectly through other clients.

## Versions and Capabilities
All versions understand the events in `lan-mouse-proto/src/lib.rs`. Whatever was added later is only sent to a device
which has announced on the same connection that it supports it:

- The device which accepts a connection sends `Hello` with its commit and its capabilities, the other one answers with
  its own. Older versions ignore the capabilities, and do not send any.
- The device which connects never sends `Hello` first, because v0.11.0 would close the connection.
- The commit is only displayed. It does not tell what a device supports.

## Sessions
If both devices support it, input is sent in numbered frames which belong to a session. A session begins when the pointer
enters the other device and ends when it leaves.

- Keys, buttons and scrolling are sent again until they are acknowledged, and take effect once and in order.
- Each frame contains the whole motion since the session began, so lost motion is part of the next frame.
- The keys and buttons which are held are reported every 100ms. Anything else is released.
- Input of a session which is over is ignored. If nothing was heard of a session for 1.2s, it is over.
- If the other device does not respond, or if input was not acknowledged 300ms after leaving, the session is abandoned:
  the other device releases everything, but nothing else takes effect anymore.
- A session belongs to the connection it began on. When a device connects again, its older connections are not used until
  pings have kept arriving on them for 300ms: what was delayed in the network does not arrive regularly, but a device with
  several addresses may still be using one of them.

See `lan-mouse-proto/src/message.rs` for the format and `src/session.rs` for both ends.

## Arrangement of the Displays
Every device has a place next to the displays of this one, like in the display settings of macOS. The pointer crosses only
where they touch, and appears at the same height on the other side. `lan-mouse-ipc/src/layout.rs` contains the geometry,
which the daemon and the frontend share.

- `place` in the configuration is the top left corner of the displays of the other device, in the coordinates of our own
  displays. All its displays are moved together. They touch ours, and never overlap anything.
- `displays` is what the device last told about its displays, for when it is offline. Before it ever did, 1920x1080 is
  assumed. They are saved after they have not changed for 5s, and at most once a minute.
- `room` is the size of the space which is kept for the device. If its displays become larger, it gets more, but only if
  nothing else is there. If there is not enough space below it, for instance, it also grows upwards. Otherwise a part of
  them is not shown and cannot be crossed, until the user moves the device. So a device never moves another one, or its
  crossing, by what it tells about itself.
- Devices which are switched off are placed after all others, so they are never in the way.
- `position` is still written, for older versions. A client without a `place` has that whole side: it leads to the whole
  opposite side, in proportion. No other side ever leads to it, even if there is no space to show it there. Another
  device which has a place on that side comes first there.
- If displays are added, removed or changed, each device moves to the nearest free place on the same side. The configured
  place stays the same, so it returns together with a display.

The device which is entered from owns the arrangement. Nothing about it is shared:

- The device which accepts a connection sends its displays every 2s and when they change. This only affects the size of its
  own block.
- When the pointer crosses, `EnterAt` contains the point where it appears. `WayBack` says at which parts of the edges it
  comes back in this session. It is sent before and then every 100ms, so losing it does not matter.
- When the pointer gets there, the answer is `LeaveAt` with that point, and the pointer continues at the matching place.
  It contains the session, so one which arrives late does not end the next session.
- While a device is controlled, its own arrangement of the controlling device has no effect. Its other clients are still
  reached as usual.

So if both users have arranged the devices differently, each direction follows the device on which it begins, and always
leads back to where it came from. There is nothing to resolve if both change something at the same time.

If the displays of either device are not known, or the other one runs an older version, a whole side leads to a whole side
as before. So far only macOS knows its displays.

## Touchpad Gestures
Scrolling with a touchpad consists of a gesture, which begins, changes and ends, and of the momentum after it. If both
devices support it, each scroll event contains its phase and its distance on both axes, in points and in lines with
fractions. Only macOS captures this, macOS and Windows emulate it. Other backends, and devices without this capability,
get the same scroll events as before.

- Momentum is only created by the device with the touchpad. The other device never adds its own.
- The sign does not depend on natural scrolling, see `input-event/src/scroll.rs`. Each device applies its own setting.
- When the pointer leaves, or a session ends for any other reason, the receiving device ends the gesture.
- The rest of a gesture during which the pointer entered or left another device scrolls neither of them.
- If a device never sends the beginning of its gestures, their phases are ignored and only the distance counts.
- Events are only merged within a phase, and only if the sending device cannot keep up.

Ordinary mouse wheels use a separate event, in units of a 120th of a notch.

Windows only knows wheels, so a touchpad is one which is turned by less than a notch, without a beginning and an end:

- Windows to macOS: anything but whole notches is sent as fine scrolling without a phase. macOS announces a separate
  capability for that, all others get wheel events as before. 120 units are 100 points or 3 lines.
- macOS to Windows: the same conversion of points. Fractions of a unit are kept for each device until the next gesture.
- Windows applies its touchpad scroll direction before anybody can see it, so that is undone when sending. When receiving,
  it is applied to touchpad gestures. Neither concerns ordinary wheels.
- How far a unit scrolls is up to the app and the "lines to scroll" setting, as for a wheel of that device.

## Smooth Motion
On a wireless network, events often arrive in bursts. Frames contain the time when they were sent, so the receiving device
can spread a burst over a few steps of 8ms instead of letting the pointer jump. Motion which arrives in time is not
delayed, and neither are keys, buttons and scrolling. See `src/pacer.rs`.
