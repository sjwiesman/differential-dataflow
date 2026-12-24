"""Terminal editing and shared JSON colors for the PDF search example."""

import codecs
import json
import os
import re
import shutil
import sys
import unicodedata

try:
    import termios
except ImportError:
    termios = None


# An unfinished string (even one ending in a backslash) is a single token.
JSON_TOKEN = re.compile(
    r'"[^"\\]*(?:\\.[^"\\]*)*(?:"|\\?\Z)|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[][{},:]'
)


def color_json(text):
    containers = []
    key = False
    parts = []
    pos = 0
    for match in JSON_TOKEN.finditer(text):
        token = match.group()
        if token in ("{", "["):
            containers.append(token)
            key = token == "{"
        elif token in ("}", "]"):
            if containers:
                containers.pop()
        elif token in (":", ","):
            key = token == "," and bool(containers) and containers[-1] == "{"
        else:
            if token.startswith('"'):
                code = "1;36" if key else "32"
            elif token in ("true", "false", "null"):
                code = "35"
            else:
                code = "33"
            parts.append(text[pos : match.start()])
            parts.append(f"\033[{code}m{token}\033[0m")
            pos = match.end()
    parts.append(text[pos:])
    return "".join(parts)


def _keys(fd):
    """Keep typeahead across prompts and redraw once per batch, including large pastes."""
    decode = codecs.getincrementaldecoder(sys.stdin.encoding)(errors="replace")
    escape = ""
    while data := os.read(fd, 4096):
        for char in decode.decode(data):
            if escape:
                escape += char
                if escape in ("\033[", "\033O") or char.isdigit() or char == ";":
                    continue
                yield escape
                escape = ""
            elif char == "\033":
                escape = char
            else:
                yield char
        yield None
    raise EOFError


def _width(line):
    return sum(1 + (unicodedata.east_asian_width(c) in "WF") for c in line if not unicodedata.combining(c))


def _invalid_constant(value):
    raise ValueError(f"{value} is not a JSON number")


def parse_query(raw):
    body = json.loads(raw, parse_constant=_invalid_constant)
    if not isinstance(body, dict):
        raise TypeError(f"Received {type(body).__name__} instead.")
    return body


def candidate(text):
    """Return None while the outer object is open. Repair line wraps in pasted strings."""
    if not text.lstrip().startswith("{"):
        raise ValueError("Expected a turbopuffer JSON object starting with {")
    depth = 0
    quoted = escaped = False
    parts = []
    start = 0
    for i, char in enumerate(text):
        if quoted and char == "\n":
            parts.append(text[start:i])
            start = i + 1
        elif escaped:
            escaped = False
        elif quoted and char == "\\":
            escaped = True
        elif char == '"':
            quoted = not quoted
        elif not quoted:
            depth += (char == "{") - (char == "}")
    if depth > 0:
        return None
    parts.append(text[start:])
    return parse_query("".join(parts))


def read_lines():
    """Line-oriented input for pipes and terminals without cursor control."""
    lines = []
    while True:
        try:
            line = input("\nsearch> " if sys.stdin.isatty() and not lines else "")
        except EOFError:
            if lines:
                raise ValueError("Incomplete JSON object at end of input")
            raise
        command = line.strip()
        if command in (":quit", ":cancel") or (not lines and command == ":reload"):
            return command
        if not lines and not command:
            continue
        lines.append(line)
        if "}" not in line and lines[0].lstrip().startswith("{"):
            continue
        body = candidate("\n".join(lines))
        if body is not None:
            return body


def reader(color):
    if termios and sys.stdin.isatty() and sys.stdout.isatty() and os.getenv("TERM") != "dumb":
        return QueryPrompt(color)
    return read_lines


PROMPT = "search> "


def position(text, columns):
    """Cursor position after soft wraps and explicit newlines."""
    lines = (PROMPT + text).split("\n")
    row = sum(1 + max(0, _width(line) - 1) // columns for line in lines[:-1])
    width = _width(lines[-1])
    return row + max(0, width - 1) // columns, (width - 1) % columns + 1 if width else 0


class QueryPrompt:
    """Edit a JSON object. Keep terminal escapes out of the submitted text."""

    def __init__(self, color):
        self.color = color
        self.fd = sys.stdin.fileno()
        self.keys = _keys(self.fd)

    def __call__(self):
        saved = termios.tcgetattr(self.fd)
        mode = termios.tcgetattr(self.fd)
        mode[3] &= ~(termios.ECHO | termios.ICANON | termios.ISIG | termios.IEXTEN)
        mode[6][termios.VMIN] = 1
        mode[6][termios.VTIME] = 0
        try:
            termios.tcsetattr(self.fd, termios.TCSANOW, mode)
            print("\033[?2004h\n" + PROMPT, end="", flush=True)
            return self.edit()
        finally:
            termios.tcsetattr(self.fd, termios.TCSANOW, saved)
            print("\033[?2004l", end="", flush=True)

    def draw(self, text, cursor, error="", done=False):
        text = text.replace("\t", " ")
        up = f"\033[{self.row}A" if self.row else ""
        display = "\r" + up + "\033[J" + PROMPT + (color_json(text) if self.color else text)
        if done:
            print(display, flush=True)
            return
        columns = shutil.get_terminal_size().columns
        end, _ = position(text, columns)
        self.row, col = position(text[:cursor], columns)
        if error:
            display += "\n" + error[: columns - 1]
            end += 1
        if cursor < len(text) or error:
            if col == columns and text[cursor : cursor + 1] != "\n" and cursor < len(text):
                self.row += 1
                col = 0
            if end > self.row:
                display += f"\033[{end - self.row}A"
            display += f"\033[{col + 1}G"
        print(display, end="", flush=True)

    def edit(self):
        self.row = 0
        text = error = ""
        cursor = 0
        pasting = False
        for key in self.keys:
            if key == "\033[200~":
                pasting = True
                continue
            paste_end = key == "\033[201~"
            if paste_end:
                pasting = False
                key = None
            if key == "\x03":
                self.draw(text + "^C", cursor, done=True)
                return ":cancel"
            if key == "\x04" and not text:
                print()
                raise EOFError
            if key is None or (key in ("\n", "\r") and not pasting):
                if pasting:
                    continue
                enter = key is not None
                if not text.strip():
                    if not enter:
                        self.draw(text, cursor)
                    continue
                command = text.rsplit("\n", 1)[-1].strip()
                if enter and (command in (":quit", ":cancel") or text.strip() == ":reload"):
                    self.draw(text, cursor, done=True)
                    return command
                if enter or paste_end or text.rstrip().endswith("}"):
                    try:
                        body = candidate(text)
                    except ValueError as exc:
                        error = str(exc)
                    else:
                        if body is not None:
                            self.draw(text, cursor, done=True)
                            return body
                        if enter:
                            text = text[:cursor] + "\n" + text[cursor:]
                            cursor += 1
                if not enter:
                    self.draw(text, cursor, error)
                continue
            error = ""
            if key in ("\x01", "\033[H", "\033OH"):
                cursor = text.rfind("\n", 0, cursor) + 1
            elif key in ("\x05", "\033[F", "\033OF"):
                cursor = text.find("\n", cursor)
                if cursor < 0:
                    cursor = len(text)
            elif key in ("\x02", "\033[D", "\033OD"):
                cursor = max(0, cursor - 1)
            elif key in ("\x06", "\033[C", "\033OC"):
                cursor = min(len(text), cursor + 1)
            elif key in ("\033[A", "\033[B"):
                start = text.rfind("\n", 0, cursor) + 1
                column = cursor - start
                if key == "\033[A" and start:
                    previous = text.rfind("\n", 0, start - 1) + 1
                    cursor = min(previous + column, start - 1)
                elif key == "\033[B" and "\n" in text[cursor:]:
                    following = text.index("\n", cursor) + 1
                    cursor = following + min(column, len(text[following:].split("\n", 1)[0]))
            elif key in ("\x04", "\033[3~"):
                text = text[:cursor] + text[cursor + 1 :]
            elif key in ("\x08", "\x7f") and cursor:
                text = text[: cursor - 1] + text[cursor:]
                cursor -= 1
            elif key == "\x15":
                text, cursor = text[cursor:], 0
            elif key == "\x0b":
                text = text[:cursor]
            elif key == "\x17":
                left = re.sub(r"\S+\s*$", "", text[:cursor])
                text, cursor = left + text[cursor:], len(left)
            elif key.isprintable() or key in ("\t", "\n", "\r"):
                char = "\n" if key == "\r" else key
                if cursor == len(text):
                    text += char
                else:
                    text = text[:cursor] + char + text[cursor:]
                cursor += 1
