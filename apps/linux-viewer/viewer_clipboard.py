"""Synchronize text via the viewer's existing GTK seat without opening helper windows."""

import os
import socket
from typing import Optional


MAX_TEXT_BYTES = 1024 * 1024


class ViewerClipboard:
    """Exchange length-prefixed UTF-8 text on a private nonblocking socket."""

    @classmethod
    def from_environment(cls, clipboard, glib, *, wayland=False) -> Optional["ViewerClipboard"]:
        fd = os.environ.pop("QUICKMOTE_CLIPBOARD_FD", None)
        if fd is None:
            return None
        try:
            if int(fd) < 3:
                return None
            sock = socket.socket(fileno=int(fd))
            sock.set_inheritable(False)
            return cls(clipboard, glib, sock, wayland=wayland)
        except (ValueError, OverflowError, OSError):
            return None

    def __init__(self, clipboard, glib, sock, *, wayland=False):
        self.clipboard = clipboard
        self.glib = glib
        self.sock = sock
        sock.setblocking(False)
        self.incoming = bytearray()
        self.outgoing = b""
        self.pending = b""
        self.last_text = None
        self.generation = 0
        self.wayland = wayland
        self.active = False
        self.input_seen = False
        self.deferred = None
        self.reading = False
        self.write_source = None
        self.read_source = glib.io_add_watch(
            sock.fileno(), glib.PRIORITY_DEFAULT, glib.IO_IN | glib.IO_HUP | glib.IO_ERR,
            self._receive,
        )
        self.handler = clipboard.connect("changed", self._changed)
        self._changed(clipboard)

    def close(self):
        if self.sock.fileno() < 0:
            return
        self.generation += 1
        self.clipboard.disconnect(self.handler)
        for source in (self.read_source, self.write_source):
            if source is not None:
                self.glib.source_remove(source)
        self.sock.close()
        self.pending = self.outgoing = b""
        self.last_text = None
        self.incoming.clear()
        self.deferred = None

    def window_active(self, active):
        if not self.wayland:
            return
        self.active = active
        if not active:
            self.input_seen = False
        self._publish()

    def input_serial_available(self):
        # GDK may deliver a press before notify::is-active for an activating click.
        self.input_seen = True
        self._publish()

    def _publish(self):
        # Wayland rejects set_selection(serial=0), but GDK still updates its
        # cached text. Wait for a real seat event and an active window first.
        if self.deferred is None or self.reading or self.sock.fileno() < 0:
            return
        if self.wayland and not (self.active and self.input_seen):
            return
        self.last_text, self.deferred = self.deferred, None
        self.clipboard.set(self.last_text)

    def _changed(self, clipboard):
        self.generation += 1
        self.reading = True
        clipboard.read_text_async(None, self._read_text, self.generation)

    def _read_text(self, clipboard, result, generation):
        try:
            text = clipboard.read_text_finish(result)
        except self.glib.Error:
            if not self.wayland:
                return
            text = None
        if generation != self.generation:
            return
        self.reading = False
        if not text or text == self.last_text:
            if not text and not self.wayland:
                self.last_text = None
            self._publish()
            return
        # A newer local copy takes precedence over an unpublished remote value.
        self.deferred = None
        if "\x00" in text or len(text) > MAX_TEXT_BYTES:
            self.last_text = None
            return
        data = text.encode("utf-8")
        if len(data) > MAX_TEXT_BYTES:
            self.last_text = None
            return
        self.last_text = text
        # Finish a partial frame before sending the most recent local change.
        self.pending = len(data).to_bytes(4, "big") + data
        if self.write_source is None:
            self.write_source = self.glib.io_add_watch(
                self.sock.fileno(), self.glib.PRIORITY_DEFAULT,
                self.glib.IO_OUT | self.glib.IO_HUP | self.glib.IO_ERR, self._send,
            )

    def _send(self, _fd, _condition):
        if not self.outgoing:
            self.outgoing, self.pending = self.pending, b""
        try:
            written = self.sock.send(self.outgoing)
        except BlockingIOError:
            return True
        except OSError:
            self.close()
            return False
        self.outgoing = self.outgoing[written:]
        if self.outgoing or self.pending:
            return True
        self.write_source = None
        return False

    def _receive(self, _fd, _condition):
        try:
            data = self.sock.recv(65536)
            if not data:
                self.close()
                return False
            self.incoming.extend(data)
            while len(self.incoming) >= 4:
                size = int.from_bytes(self.incoming[:4], "big")
                if not 0 < size <= MAX_TEXT_BYTES:
                    self.close()
                    return False
                if len(self.incoming) < size + 4:
                    break
                text = self.incoming[4:4 + size].decode("utf-8")
                del self.incoming[:4 + size]
                if text == self.last_text and self.deferred is None:
                    continue
                if "\x00" not in text:
                    self.generation += 1
                    self.reading = False
                    # A queued local change predating this update is obsolete.
                    # Never cancel a frame whose length prefix has already gone out.
                    self.pending = b""
                    if not self.outgoing and self.write_source is not None:
                        self.glib.source_remove(self.write_source)
                        self.write_source = None
                    self.deferred = text if text != self.last_text else None
                    self._publish()
        except BlockingIOError:
            return True
        except (OSError, UnicodeError, self.glib.Error):
            self.close()
            return False
        return True
