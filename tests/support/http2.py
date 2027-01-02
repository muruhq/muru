"""HTTP/2 clients for the tests: a connection whose reads and answers a
test decides on, and a WebSocket by the extended CONNECT of RFC 8441,
which no WebSocket client library speaks, so this one opens the stream
with h2 and frames the messages itself.
"""

from __future__ import annotations

import contextlib
import os
import socket
import time

import h2.config
import h2.connection
import h2.events
import h2.settings

# The types of two frames, and the flag of a PING that answers one (RFC 9113).

PING = 6
GOAWAY = 7
ACK = 1


class Connection:
    """A cleartext HTTP/2 connection, which answers nothing by itself
    between the calls made on it."""

    def __init__(self, port: int) -> None:
        self.protocol = h2.connection.H2Connection(
            h2.config.H2Configuration(client_side=True, header_encoding="utf-8")
        )
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=20)
        self.statuses: dict[int, int] = {}
        self.ended: set[int] = set()
        self.reset: set[int] = set()
        self.taken: dict[int, int] = {}
        self.going_away = False
        self.received = b""
        self.protocol.initiate_connection()
        self.sock.sendall(self.protocol.data_to_send())

    def start(self, path: str) -> int:
        """Send a GET and return its stream, without waiting for anything."""

        stream: int = self.protocol.get_next_available_stream_id()
        self.protocol.send_headers(
            stream,
            [
                (":method", "GET"),
                (":scheme", "http"),
                (":path", path),
                (":authority", "localhost"),
            ],
            end_stream=True,
        )
        self.sock.sendall(self.protocol.data_to_send())
        return stream

    def read(self, answer: bool = True) -> bool:
        """Read once, and answer what has to be, a PING above all, unless
        told not to. False when the edge has closed the connection."""

        try:
            data = self.sock.recv(65536)
        except ConnectionError:
            return False

        if not data:
            return False

        self.received += data

        while (frame := self.frame()) is not None:
            self.handle(frame, answer)

        if answer:
            with contextlib.suppress(ConnectionError):
                self.sock.sendall(self.protocol.data_to_send())

        return True

    def frame(self) -> bytes | None:
        """Take the next whole frame from what has been received."""

        length = 9 + int.from_bytes(self.received[:3], "big")

        if len(self.received) < max(length, 9):
            return None

        frame, self.received = self.received[:length], self.received[length:]
        return frame

    def handle(self, frame: bytes, answer: bool) -> None:
        """Take a frame in. GOAWAY and PING are dealt with here, since h2
        takes a connection for closed after the first, and refuses the
        PING that follows it."""

        kind, flags = frame[3], frame[4]

        if kind == GOAWAY:
            self.going_away = True
            return

        if kind == PING:
            if answer and not flags & ACK:
                with contextlib.suppress(ConnectionError):
                    self.sock.sendall(frame[:4] + bytes([ACK]) + frame[5:])

            return

        for event in self.protocol.receive_data(frame):
            if isinstance(event, h2.events.ResponseReceived):
                self.statuses[event.stream_id] = int(dict(event.headers)[":status"])
            elif isinstance(event, h2.events.StreamEnded):
                self.ended.add(event.stream_id)
            elif isinstance(event, h2.events.StreamReset):
                self.reset.add(event.stream_id)
            elif isinstance(event, h2.events.DataReceived):
                self.taken[event.stream_id] = self.taken.get(event.stream_id, 0) + len(event.data)

    def room(self, count: int, stream: int | None = None) -> None:
        """Give the edge room to send `count` bytes more, on the connection
        or on one of its streams."""

        self.protocol.increment_flow_control_window(count, stream)
        self.sock.sendall(self.protocol.data_to_send())

    def finish(self, stream: int) -> int:
        """The status of a stream's response, once all of it is there."""

        while stream not in self.ended:
            assert self.read(), "the edge closed the connection"

        return self.statuses[stream]

    def get(self, path: str) -> int:
        """Send a GET and return the status it is answered with."""

        return self.finish(self.start(path))

    def until_closed(self, answer: bool = True) -> None:
        """Read until the edge closes the connection."""

        while self.read(answer):
            pass

        self.sock.close()


def _masked_text(text: str) -> bytes:
    """One masked text frame, as a client sends it."""

    data = text.encode()
    assert len(data) < 126, "a short message keeps the framing simple"
    mask = os.urandom(4)
    masked = bytes(byte ^ mask[index % 4] for index, byte in enumerate(data))
    return bytes([0x81, 0x80 | len(data)]) + mask + masked


def echo_over_http2(
    port: int,
    path: str,
    message: str,
    authority: str,
    headers: dict[str, str] | None = None,
    pause: float = 0.0,
) -> tuple[int, str]:
    """Open a WebSocket at `path` over cleartext HTTP/2, send `message` and
    read one text message back. With a `pause` the message is sent that
    many seconds after the WebSocket has opened.

    Returns the status the CONNECT was answered with and the message, which
    is empty when the status is not 200.
    """

    connection = h2.connection.H2Connection(
        h2.config.H2Configuration(client_side=True, header_encoding="utf-8")
    )
    sock = socket.create_connection(("127.0.0.1", port), timeout=10)

    def events() -> list[h2.events.Event]:
        data = sock.recv(65536)
        assert data, "the edge closed the connection"
        received = connection.receive_data(data)
        sock.sendall(connection.data_to_send())
        return received

    try:
        connection.initiate_connection()
        sock.sendall(connection.data_to_send())

        # The edge's settings must allow extended CONNECT before the
        # stream may open with :protocol.

        allowed = False

        while not allowed:
            for event in events():
                if isinstance(event, h2.events.RemoteSettingsChanged):
                    changed = event.changed_settings.get(
                        h2.settings.SettingCodes.ENABLE_CONNECT_PROTOCOL
                    )
                    allowed = changed is not None and changed.new_value == 1

        stream = connection.get_next_available_stream_id()
        request = [
            (":method", "CONNECT"),
            (":protocol", "websocket"),
            (":scheme", "http"),
            (":path", path),
            (":authority", authority),
            ("sec-websocket-version", "13"),
            *(headers or {}).items(),
        ]
        connection.send_headers(stream, [(name.lower(), value) for name, value in request])
        sock.sendall(connection.data_to_send())

        # The answer, then the echo of the message, which arrives as one
        # unmasked text frame.

        status = 0
        received = b""

        while True:
            for event in events():
                if isinstance(event, h2.events.ResponseReceived):
                    status = int(dict(event.headers)[":status"])

                    if status != 200:
                        return status, ""

                    time.sleep(pause)
                    connection.send_data(stream, _masked_text(message))
                    sock.sendall(connection.data_to_send())
                elif isinstance(event, h2.events.DataReceived):
                    connection.acknowledge_received_data(event.flow_controlled_length, stream)
                    sock.sendall(connection.data_to_send())
                    received += event.data
                elif isinstance(event, h2.events.StreamReset):
                    return status, ""

            if len(received) >= 2 and len(received) >= 2 + received[1]:
                assert received[0] == 0x81, received
                return status, received[2 : 2 + received[1]].decode()
    finally:
        sock.close()
