#!/usr/bin/python3
"""JSON interface to the target session's AT-SPI desktop."""

import json
import math
import sys
import warnings


def probe(call, default):
    """A stale accessible or unsupported interface must not stop the walk."""
    try:
        result = call()
        return default if result is None else result
    except Exception:
        return default


def action_names(atspi, accessible):
    actions = accessible.get_action_iface()
    if actions is None:
        return []
    # The Trixie typelib exposes the stable action name through this
    # deprecated method. Localized labels are unsuitable for the action API.
    with warnings.catch_warnings():
        warnings.filterwarnings("ignore", category=DeprecationWarning,
                                message=r"Atspi\.Action\.get_action_name is deprecated")
        return [
            probe(lambda: atspi.Action.get_action_name(actions, index), "")
            for index in range(probe(lambda: atspi.Action.get_n_actions(actions), 0))
        ]


def node_info(atspi, accessible, path, app):
    node = {
        "path": "/".join(map(str, path)),
        "app": app,
        "role": probe(accessible.get_role_name, ""),
        "name": probe(accessible.get_name, ""),
        "states": probe(
            lambda: [s.value_nick for s in accessible.get_state_set().get_states()], []
        ),
        "actions": [name for name in probe(lambda: action_names(atspi, accessible), []) if name],
        "bounds": [0, 0, 0, 0],
    }
    component = probe(accessible.get_component_iface, None)
    if component is not None:
        rect = probe(lambda: component.get_extents(atspi.CoordType.SCREEN), None)
        if rect is not None:
            node["bounds"] = [rect.x, rect.y, rect.width, rect.height]
    text = probe(accessible.get_text_iface, None)
    if text is not None:
        # The interface proxy is also an Accessible. Call Text explicitly
        # to avoid its deprecated, same-named interface accessor.
        content = probe(
            lambda: atspi.Text.get_text(text, 0, atspi.Text.get_character_count(text)),
            None,
        )
        if content is not None:
            node["text"] = content
    value = probe(accessible.get_value_iface, None)
    if value is not None:
        current = probe(value.get_current_value, None)
        if current is not None and math.isfinite(current):
            node["value"] = current
    return node


def children(accessible):
    for index in range(probe(accessible.get_child_count, 0)):
        child = probe(lambda: accessible.get_child_at_index(index), None)
        if child is not None:
            yield index, child


def tree(atspi, desktop, request):
    limit = request.get("max", 400)
    if type(limit) is not int or limit < 0:
        raise ValueError("max must be a non-negative integer")
    app_filter = request.get("app")
    if app_filter is not None and not isinstance(app_filter, str):
        raise ValueError("app must be a string or null")
    app_filter = (app_filter or "").casefold()
    nodes = []
    for index, accessible in children(desktop):
        app = probe(accessible.get_name, "")
        if app_filter not in app.casefold():
            continue
        # Iterators make depth-first traversal lazy even for very wide trees.
        stack = [((), iter([(index, accessible)]))]
        while stack and len(nodes) < limit:
            parent, siblings = stack[-1]
            entry = next(siblings, None)
            if entry is None:
                stack.pop()
                continue
            index, accessible = entry
            path = (*parent, index)
            nodes.append(node_info(atspi, accessible, path, app))
            stack.append((path, children(accessible)))
        if len(nodes) >= limit:
            break
    return nodes


def act(atspi, desktop, request):
    path = request.get("path")
    if not isinstance(path, str) or not all(
        part.isascii() and part.isdecimal() for part in path.split("/")
    ):
        raise ValueError("path must contain slash-separated child indices")
    accessible = desktop
    for part in path.split("/"):
        accessible = accessible.get_child_at_index(int(part))
        if accessible is None:
            raise ValueError("accessible not found at this path")

    text = request.get("text")
    if text is not None:
        if not isinstance(text, str):
            raise ValueError("text must be a string or null")
        editable = accessible.get_editable_text_iface()
        if editable is None or not atspi.EditableText.set_text_contents(editable, text):
            raise ValueError("could not set text on this accessible")
        return {"ok": True}

    action = request.get("action")
    if not isinstance(action, str) or not action:
        raise ValueError("action must be a non-empty string")
    for index, name in enumerate(action_names(atspi, accessible)):
        if action.casefold() == name.casefold():
            if atspi.Action.do_action(accessible.get_action_iface(), index):
                return {"ok": True}
            raise ValueError(f"action failed: {action}")
    raise ValueError(f"action not available: {action}")


def main():
    request = {}
    try:
        request = json.loads(sys.argv[1])
        if not isinstance(request, dict) or request.get("op") not in ("act", "tree"):
            raise ValueError("expected a JSON object with op=tree or op=act")
        import gi

        gi.require_version("Atspi", "2.0")
        from gi.repository import Atspi

        if Atspi.init() not in (0, 1):
            raise RuntimeError("could not connect to AT-SPI")
        desktop = Atspi.get_desktop(0)
        if desktop is None:
            raise RuntimeError("AT-SPI desktop is unavailable")
        result = tree(Atspi, desktop, request) if request["op"] == "tree" else act(Atspi, desktop, request)
        output = json.dumps(result, allow_nan=False)
    except Exception as error:
        if isinstance(request, dict) and request.get("op") == "tree":
            output = "[]"
        else:
            output = json.dumps({"ok": False, "error": str(error)})
    print(output)


if __name__ == "__main__":
    main()
