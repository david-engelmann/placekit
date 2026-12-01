"""Round 64 pins for the extension stub integer widths.

The extension stub declares plain int at the slots whose
bindings read narrower widths. The rank in a mask sorted order
key is an unsigned 8 bit value, and a payload depth trace event
is a single unsigned 64 bit value, its kind tag in the lowest
bit and its depth in the bits above it (the packed form the
decoder batch's fifth slice crossed to). No exact stub type
states those widths without misdescribing what the core
accepts, so the stub now carries the widths as prose beside
the two declarations, and these pins hold the runtime to the
stated boundaries. A value at the top of a width is accepted
and judged, and a value one past the width or below zero
raises OverflowError before any judgement happens. The Python
layer itself only ever mints 0 and 1 at the rank and kind
slots, and the prose states that beside the widths.
"""

from __future__ import annotations

import pytest

from placekit import _placekit


def test_sorted_order_rank_accepts_the_top_of_its_width():
    assert _placekit.mask_sorted_order([(255, b"ab")]) == [0]
    assert _placekit.mask_sorted_order([(0, b"ab"), (255, b"cd")]) == [0, 1]


def test_sorted_order_rank_refuses_past_its_width():
    with pytest.raises(OverflowError):
        _placekit.mask_sorted_order([(256, b"ab")])


def test_sorted_order_rank_refuses_below_zero():
    with pytest.raises(OverflowError):
        _placekit.mask_sorted_order([(-1, b"ab")])


def test_depth_trace_event_accepts_both_kind_tags():
    # A mapping event and a sequence event at depth 1, packed as
    # (depth << 1) | kind, are 2 and 3.
    assert _placekit.models_payload_depth_within_limit([2]) is True
    assert _placekit.models_payload_depth_within_limit([3]) is True


def test_depth_trace_event_accepts_the_top_of_its_width():
    # An event at the top of the 64 bit width is read and judged,
    # and the judgement is False against the core depth limit,
    # since its depth field sits far past the limit.
    assert (
        _placekit.models_payload_depth_within_limit([18446744073709551615])
        is False
    )


def test_depth_trace_event_refuses_past_its_width():
    with pytest.raises(OverflowError):
        _placekit.models_payload_depth_within_limit([18446744073709551616])


def test_depth_trace_event_refuses_below_zero():
    with pytest.raises(OverflowError):
        _placekit.models_payload_depth_within_limit([-1])


def test_depth_trace_depth_at_the_old_top_is_judged():
    # A depth at the top of the pair form's 32 bit width, packed
    # as 4294967295 << 1, is read and judged False.
    assert _placekit.models_payload_depth_within_limit([8589934590]) is False


def test_depth_trace_depth_past_the_old_width_is_judged():
    # The packed form's depth field is wider than the pair form's
    # 32 bit width, so a depth one past that width is accepted
    # and judged False rather than refused. No walk can mint such
    # a depth, since the walk stops at the first visit past 128.
    assert _placekit.models_payload_depth_within_limit([8589934592]) is False
