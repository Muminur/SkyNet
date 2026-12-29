"""Keep the planner's zooms and accessibility hints tied to the same region."""

import asyncio

import pytest

from skynet.types import DisplayGeometry, Frame

from test_guide import guide_brain
from brain_host import as_brain_host


@pytest.fixture(autouse=True)
def _mac_brain(monkeypatch):
    # The gates here (guide_brain) name macOS: the brain reads key names like a Mac
    # on every runner (tests/conftest.py).
    as_brain_host(monkeypatch, "macos")


@pytest.mark.parametrize("screens", [1, 2, 3])
def test_inspect_numbers_crops_after_the_actual_screen_frames(screens):
    brain, _ = guide_brain(["inspect 96 64 80 70\ninspect 4 5 10 8\n", 'say "OK"\n'])
    brain.cfg.frames_per_turn = 3
    frame = brain.ring.newest()
    for i in range(1, screens):
        brain.ring.push(Frame(frame.jpeg, frame.width, frame.height, 0.1 + i))
    asyncio.run(brain.run("Explain the fields"))

    call = brain.provider.calls[1]
    context = call["messages"][1].content
    assert call["images"] == screens + 2
    assert f"image {screens} for screen coordinates" in context
    assert f"Image {screens + 1} shows inspect (96, 64, 128, 96)" in context
    assert f"Image {screens + 2} shows inspect (4, 5, 14, 13)" in context


@pytest.mark.parametrize(
    ("limit", "screens", "sent", "kept"),
    [(3, 1, 3, 2), (3, 3, 3, 2), (4, 3, 4, 3), (5, 3, 5, 3), (1, 1, 1, 0), (None, 3, 6, 3)],
)
def test_a_model_with_an_image_limit_always_gets_the_screenshot(limit, screens, sent, kept):
    """Groq takes 3 images: with 3 zooms the screenshot was the one left out."""
    lines = ["inspect 0 0 20 10", "inspect 30 0 20 10", "inspect 60 0 20 10"]
    brain, _ = guide_brain(["\n".join(lines) + "\n", 'say "OK"\n'])
    provider, seen = brain.provider, []
    provider.max_images = limit
    brain.cfg.frames_per_turn = 3
    frame = brain.ring.newest()
    for i in range(1, screens):
        brain.ring.push(Frame(frame.jpeg, frame.width, frame.height, 0.1 + i))
    stream = provider.stream
    provider.stream = lambda messages, *, images=(), **kw: (
        seen.append(list(images)) or stream(messages, images=images, **kw)
    )
    asyncio.run(brain.run("Explain the fields"))

    context, images = provider.calls[1]["messages"][1].content, seen[1]
    zooms = [f"inspect ({x}, 0, {x + 20}, 10)" for x in (0, 30, 60)]
    assert len(images) == sent and [i.label for i in images[-kept:] if kept] == zooms[:kept]
    screen = sent - kept
    assert images[screen - 1] is brain.ring.latest()[0]  # the newest screenshot, where the text says it is
    assert f"Use image {screen} for screen coordinates." in context
    for i, zoom in enumerate(zooms):
        assert (f"Image {screen + 1 + i} shows {zoom}" in context) == (i < kept)
    left_out = f"Left out, since this model takes at most {limit} images: {', '.join(zooms[kept:])}."
    assert (left_out in context) == (kept < 3) and ("Left out" in context) == (kept < 3)


@pytest.mark.parametrize(
    ("region", "center"),
    [
        ("96 64 80 70", (112, 80)),  # clipped right and bottom
        ("-8 -4 20 14", (6, 5)),  # clipped left and top
        ("4 5 1 1", (4.5, 5.5)),  # one pixel
    ],
)
def test_inspect_queries_the_center_of_the_visible_pixels(region, center):
    brain, _ = guide_brain([f"inspect {region}\n", 'say "OK"\n'])
    brain.ring.newest().display = DisplayGeometry(1, -300, -50, 256, 192)
    seen = []
    brain.ax_chain = lambda x, y: seen.append((x, y)) or []
    asyncio.run(brain.run("Explain the field"))
    assert seen == [(-300 + 2 * center[0], -50 + 2 * center[1])]
    assert brain.provider.calls[1]["images"] == 2


def test_outside_inspect_does_not_report_an_unrelated_edge_control():
    brain, _ = guide_brain(["inspect 180 120 20 10\n", 'say "OK"\n'])
    brain.ring.newest().display = DisplayGeometry(1, 0, 0, 128, 96)
    seen = []
    brain.ax_chain = lambda x, y: seen.append((x, y)) or []
    asyncio.run(brain.run("Explain the field"))
    assert not seen
    call = brain.provider.calls[1]
    assert call["images"] == 1
    assert "outside the screenshot" in call["messages"][1].content
