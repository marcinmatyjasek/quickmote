"""Regression tests for the Linux startup path and private GTK clipboard pipe."""

import os
import socket
import struct
import threading
import unittest
from unittest.mock import Mock, patch

import quickmote_linux_viewer as viewer
from viewer_clipboard import MAX_TEXT_BYTES, ViewerClipboard


class StartupTests(unittest.TestCase):
    def test_pipe_drains_before_gtk_and_preserves_decode_order(self):
        read_fd, write_fd = os.pipe()
        self.addCleanup(os.close, read_fd)
        ready = threading.Event()

        def write_burst():
            with os.fdopen(write_fd, "wb") as stream:
                # A burst larger than the OS pipe and the live six-frame queue.
                for seq in range(32):
                    header = struct.pack("!QIIIQQ", seq, 1920, 1200, 3 if seq == 0 else 2, 0, 0)
                    body = header + bytes([seq]) * 8192
                    stream.write(b"QM2H" + struct.pack("!I", len(body)) + body)
            ready.set()

        def create(_config, source):
            threading.Thread(target=write_burst, daemon=True).start()
            self.assertTrue(ready.wait(2), "writer blocked waiting for GTK startup")
            for seq in range(32):
                packet = viewer.PipeProtocolDecoder.read_next_packet(source)
                self.assertEqual(packet.sequence, seq)
                self.assertEqual(packet.is_keyframe, seq == 0)
                self.assertEqual(packet.payload, bytes([seq]) * 8192)
            self.assertIsNone(viewer.PipeProtocolDecoder.read_next_packet(source))
            return 0

        with patch.object(viewer.sys, "stdin") as stdin, patch.object(
            viewer, "_create_gtk_viewer", side_effect=create
        ):
            stdin.fileno.return_value = read_fd
            self.assertEqual(viewer.main([]), 0)

    def test_close_while_cli_keeps_stdin_open(self):
        read_fd, write_fd = os.pipe()
        self.addCleanup(os.close, read_fd)
        self.addCleanup(os.close, write_fd)
        source = viewer.EarlyPipeReader(read_fd)
        source.close()
        self.assertFalse(source._thread.is_alive())
        self.assertEqual(source.read(8), b"")


class ClipboardTests(unittest.TestCase):
    def setUp(self):
        self.clipboard = Mock()
        self.glib = Mock(IO_IN=1, IO_OUT=2, IO_HUP=4, IO_ERR=8, Error=RuntimeError)
        self.glib.io_add_watch.side_effect = [1, 2, 3, 4]
        self.peer, sock = socket.socketpair()
        self.addCleanup(self.peer.close)
        self.peer.settimeout(1)
        self.bridge = ViewerClipboard(self.clipboard, self.glib, sock)
        self.addCleanup(self.bridge.close)

    def change(self, text):
        self.bridge._changed(self.clipboard)
        self.clipboard.read_text_finish.return_value = text
        self.bridge._read_text(self.clipboard, None, self.bridge.generation)

    @staticmethod
    def frame(text):
        data = text.encode()
        return struct.pack("!I", len(data)) + data

    def test_only_connect_with_negotiated_descriptor(self):
        with patch.dict(os.environ, {}, clear=True):
            self.assertIsNone(ViewerClipboard.from_environment(Mock(), self.glib))
            os.environ["QUICKMOTE_CLIPBOARD_FD"] = "-1"
            self.assertIsNone(ViewerClipboard.from_environment(Mock(), self.glib))

    def test_local_changes_coalesce_and_remote_text_does_not_echo(self):
        self.change("earlier")
        self.change("Gęślą")
        self.assertFalse(self.bridge._send(None, 0))
        self.assertEqual(self.peer.recv(100), self.frame("Gęślą"))
        self.change("pending local change")
        generation = self.bridge.generation
        data = self.frame("Zażółć")
        for piece in (data[:2], data[2:6], data[6:]):
            self.peer.sendall(piece)
            self.assertTrue(self.bridge._receive(None, 0))
        self.clipboard.set.assert_called_once_with("Zażółć")
        self.clipboard.read_text_finish.return_value = "late callback"
        self.bridge._read_text(self.clipboard, None, generation)
        self.change("Zażółć")
        self.assertIsNone(self.bridge.write_source)
        self.assertFalse(self.bridge.pending)

    def test_wayland_waits_for_active_input_and_coalesces_remote_updates(self):
        self.bridge.wayland = True
        self.bridge.window_active(True)
        self.peer.sendall(self.frame("older") + self.frame("latest"))
        self.assertTrue(self.bridge._receive(None, 0))
        self.clipboard.set.assert_not_called()
        self.bridge.input_serial_available()
        self.clipboard.set.assert_called_once_with("latest")
        self.bridge.window_active(False)
        self.peer.sendall(self.frame("inactive"))
        self.assertTrue(self.bridge._receive(None, 0))
        self.bridge.input_serial_available()  # Activating press can precede focus.
        self.clipboard.set.assert_called_once()
        self.bridge.window_active(True)
        self.clipboard.set.assert_called_with("inactive")
        self.bridge.window_active(False)
        self.peer.sendall(self.frame("cancelled"))
        self.assertTrue(self.bridge._receive(None, 0))
        self.bridge.close()
        self.bridge.window_active(True)
        self.bridge.input_serial_available()
        self.assertEqual(self.clipboard.set.call_count, 2)

    def test_wayland_newer_local_copy_wins_even_with_async_read_pending(self):
        self.bridge.wayland = True
        self.peer.sendall(self.frame("remote"))
        self.assertTrue(self.bridge._receive(None, 0))
        self.bridge._changed(self.clipboard)
        self.bridge.window_active(True)
        self.bridge.input_serial_available()
        self.clipboard.set.assert_not_called()
        self.clipboard.read_text_finish.return_value = "new local copy"
        self.bridge._read_text(self.clipboard, None, self.bridge.generation)
        self.bridge.input_serial_available()
        self.clipboard.set.assert_not_called()
        self.assertFalse(self.bridge._send(None, 0))
        self.assertEqual(self.peer.recv(100), self.frame("new local copy"))

    def test_oversized_text_is_rejected_in_both_directions(self):
        self.change("ś" * (MAX_TEXT_BYTES // 2 + 1))
        self.assertIsNone(self.bridge.write_source)
        self.peer.sendall(struct.pack("!I", MAX_TEXT_BYTES + 1))
        self.assertFalse(self.bridge._receive(None, 0))
        self.clipboard.set.assert_not_called()
        self.clipboard.disconnect.assert_called_once()
        self.assertEqual(self.peer.recv(1), b"")
