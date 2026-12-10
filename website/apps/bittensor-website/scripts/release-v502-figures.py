# /// script
# requires-python = ">=3.10"
# dependencies = ["matplotlib>=3.9", "numpy>=1.26"]
# ///
"""Draws the figures of the V502 release page (lending: shorts, longs and buying longs).

Run from the repository root:

    uv run website/apps/bittensor-website/scripts/release-v502-figures.py

It reads `release-v502-snapshot.json` (next to this script) and writes four PNG files into
`website/apps/bittensor-website/public/images/content/v502-lending/`:

- `base-rate-vs-root-proportion.png`
- `rate-vs-utilisation.png`
- `long-collateral-vs-pool-share.png`
- `position-lifecycle.png`

and prints the numbers the page quotes. The drawing style is that of
`release-v500-figures.py`: same fonts, colours, sizes and annotation style. The formulas are
those of `docs/lending/SPEC-v2.3.md` (section 7) and `docs/lending/SPEC-longs.md` (sections 4
and 7), at the launch settings of `pallets/lending/src/params.rs`, in floating point. The chain
computes them in fixed point and rounds in the pool's favour. The dots and marks are the
non-root subnets of mainnet at the block of the snapshot, read with no transaction. The
loan-to-value of a long is computed by a Python model of the dump cover, not by the runtime.
"""

from __future__ import annotations

import json
from pathlib import Path

import matplotlib

matplotlib.use("Agg")

import matplotlib.pyplot as plt
import numpy as np
from matplotlib.patches import FancyArrowPatch, FancyBboxPatch

HERE = Path(__file__).resolve().parent
OUT = HERE.parent / "public/images/content/v502-lending"
SNAPSHOT = json.loads((HERE / "release-v502-snapshot.json").read_text())
SUBNETS = {s["netuid"]: s for s in SNAPSHOT["subnets"]}
MAINNET_BLOCK = SNAPSHOT["block"]

# Launch settings (pallets/lending/src/params.rs).
APR = 18.0  # apr_bps = 1,800, shorts and longs alike
CAP = 200.0  # rate_cap_bps = 20,000, shorts and longs alike
BLOCKS_PER_YEAR = 2_628_000
MAX_DURATION_BLOCKS = 50_400
CHARGE_INTERVAL_BLOCKS = 1_800
LIFT_CAP = 0.01  # max_long_share_bps = 100
SHORT_COVER = 4.0  # cover_bps = 40,000
DUMP_COVER = 1.0  # dump_cover_bps = 10,000

# Two named mainnet subnets, as on the V500 page.
MARKS = {"Chutes (subnet 64)": 64, "Lium (subnet 51)": 51}

INK = "#292929"
ACCENT = "#d15168"
BLUE = "#2f6f9f"
GREEN = "#3c8d6b"
AMBER = "#b7791f"
GRAY = "#8a8a8a"
LIGHT = "#e6e6e6"
PALE = "#f6f6f6"

plt.rcParams.update(
    {
        "font.family": "DejaVu Sans",
        "font.size": 10.5,
        "text.color": INK,
        "axes.edgecolor": INK,
        "axes.labelcolor": INK,
        "axes.titlesize": 12.5,
        "axes.titleweight": "bold",
        "axes.titlelocation": "left",
        "axes.spines.top": False,
        "axes.spines.right": False,
        "axes.grid": True,
        "grid.color": LIGHT,
        "grid.linewidth": 0.8,
        "xtick.color": INK,
        "ytick.color": INK,
        "legend.frameon": False,
        "figure.facecolor": "white",
        "savefig.facecolor": "white",
        "savefig.dpi": 180,
    }
)


def base_rate(root_proportion):
    """`min(cap, max(apr, y))` with `y = 2 x root proportion`, in percent a year."""
    staker_yield = 200.0 * np.asarray(root_proportion, dtype=float)
    return np.minimum(CAP, np.maximum(APR, staker_yield))


def rate(base, utilisation):
    """`min(cap, base x max(1, u))`, in percent a year."""
    return np.minimum(CAP, base * np.maximum(1.0, np.asarray(utilisation, dtype=float)))


def long_cover(pool_tao, pool_alpha, supply, lift_tao, *, alpha_weight=0.5):
    """The dump cover of a long (SPEC-longs.md section 4), at launch settings.

    Returns the alpha the holder must lock, the two parts of the cover and the loan-to-value
    at the spot price. `None` if no amount of alpha covers the lift.
    """
    tao_weight = 1.0 - alpha_weight
    share = lift_tao / pool_tao
    lifted_alpha = lift_tao * pool_alpha / pool_tao
    tao_after = pool_tao - lift_tao
    alpha_after = pool_alpha - lifted_alpha
    dump = supply * (1.0 - (1.0 - share) ** (1.0 / alpha_weight)) * DUMP_COVER
    interest = lift_tao * (CAP / 100.0) * MAX_DURATION_BLOCKS / BLOCKS_PER_YEAR
    collateral = max(dump - lifted_alpha, 0.0)
    headroom = 0.0
    # The headroom reads the pool as it is with all the alpha but this long's in it, so it
    # depends on the collateral. The amount settles in a few rounds.
    for _ in range(300):
        dumped_alpha = max(supply - (collateral + lifted_alpha), alpha_after)
        dumped_tao = tao_after * (alpha_after / dumped_alpha) ** (alpha_weight / tao_weight)
        if interest >= dumped_tao:
            return None
        headroom = dumped_alpha * (
            (dumped_tao / (dumped_tao - interest)) ** (tao_weight / alpha_weight) - 1.0
        )
        settled = max(dump + headroom - lifted_alpha, 0.0)
        if abs(settled - collateral) <= 1e-12 * max(1.0, settled):
            collateral = settled
            break
        collateral = settled
    spot = pool_tao / pool_alpha
    value = collateral * spot
    return {
        "lifted_alpha": lifted_alpha,
        "dump": dump,
        "headroom": headroom,
        "required": dump + headroom,
        "collateral": collateral,
        "collateral_value": value,
        "multiple": value / lift_tao,
        "ltv": lift_tao / value,
    }


def cover_at_cap(pool_share):
    """The cover of the largest lift the 1% cap allows, on a pool that holds `pool_share` of
    the subnet's alpha. The result depends on the share only, not on the size of the pool."""
    pool_tao, pool_alpha = 1.0, 1.0
    lift = pool_tao * LIFT_CAP / (1.0 + LIFT_CAP)
    return long_cover(pool_tao, pool_alpha, pool_alpha / pool_share, lift)


def save(fig, name):
    OUT.mkdir(parents=True, exist_ok=True)
    path = OUT / name
    fig.savefig(path, bbox_inches="tight", pad_inches=0.25)
    plt.close(fig)
    print(f"wrote {path.name}")


def percent_axis(axis, which="both"):
    fmt = matplotlib.ticker.FuncFormatter(lambda value, _: f"{value:g}%")
    if which in ("both", "x"):
        axis.xaxis.set_major_formatter(fmt)
    if which in ("both", "y"):
        axis.yaxis.set_major_formatter(fmt)


def figure_base_rate():
    fig, axis = plt.subplots(figsize=(9.0, 5.0))
    root = np.linspace(0.0, 1.0, 2001)
    axis.plot(
        100 * root,
        200 * root,
        color=GRAY,
        linewidth=1.4,
        linestyle=(0, (5, 4)),
        label="staker yield estimate: y = 2 × root proportion",
    )
    axis.plot(
        100 * root,
        base_rate(root),
        color=ACCENT,
        linewidth=2.6,
        label="base rate = min(200%, max(18%, y))",
    )
    floor_end = APR / 2.0
    axis.axvspan(0, floor_end, color=PALE, zorder=0)
    line = {"arrowstyle": "-", "color": GRAY, "linewidth": 0.9}
    axis.annotate(
        "floor: 18% a year,\nup to a root\nproportion of 9%",
        xy=(floor_end / 2, APR + 1.5),
        xytext=(2.5, 88),
        arrowprops=line,
        fontsize=9.5,
    )
    axis.annotate(
        "cap: 200% a year,\nreached at a root proportion of 100%",
        xy=(99.2, CAP - 1.0),
        xytext=(38, 172),
        arrowprops=line,
        fontsize=9.5,
        va="center",
    )
    dots = list(SUBNETS.values())
    axis.scatter(
        [s["root_proportion_pct"] for s in dots],
        [s["base_rate_pct"] for s in dots],
        color=INK,
        s=14,
        alpha=0.7,
        zorder=5,
        label=f"the {len(dots)} subnets of mainnet, block {MAINNET_BLOCK:,}",
    )
    text_at = {"Chutes (subnet 64)": (22, 9), "Lium (subnet 51)": (25, 118)}
    for name, netuid in MARKS.items():
        s = SUBNETS[netuid]
        axis.scatter([s["root_proportion_pct"]], [s["base_rate_pct"]], color=INK, s=34, zorder=6)
        axis.annotate(
            f"{name}\nroot proportion {s['root_proportion_pct']:.2f}%\nbase rate {s['base_rate_pct']:.2f}%",
            xy=(s["root_proportion_pct"], s["base_rate_pct"]),
            xytext=text_at[name],
            arrowprops=line,
            fontsize=9.5,
        )
    axis.set_xlim(0, 100)
    axis.set_ylim(0, 215)
    axis.set_xticks(range(0, 101, 10))
    axis.set_yticks(range(0, 201, 25))
    percent_axis(axis)
    axis.set_xlabel("root proportion of the subnet")
    axis.set_ylabel("rate, a year")
    axis.set_title("Base rate against the subnet's root proportion")
    axis.legend(loc="lower right", bbox_to_anchor=(1.0, 0.03))
    save(fig, "base-rate-vs-root-proportion.png")


def figure_utilisation():
    fig, axis = plt.subplots(figsize=(9.0, 5.0))
    utilisation = np.linspace(0.0, 12.0, 2401)
    lium = SUBNETS[51]["root_proportion_pct"] / 100
    cases = (
        (0.05, ACCENT),
        (lium, BLUE),
        (0.25, GREEN),
        (0.50, AMBER),
    )
    for root_value, colour in cases:
        base = float(base_rate(root_value))
        label = f"root proportion {100 * root_value:.4g}%: base rate {base:.4g}%"
        axis.plot(utilisation, rate(base, utilisation), color=colour, linewidth=2.3, label=label)
        knee = CAP / base
        if knee <= 12:
            axis.scatter([knee], [CAP], color=colour, s=26, zorder=5)
    axis.axvline(1.0, color=GRAY, linewidth=1.0, linestyle=(0, (4, 4)))
    axis.text(1.12, 6, "u = 1", color=GRAY, fontsize=9.5)
    axis.axhline(CAP, color=GRAY, linewidth=1.0, linestyle=(0, (4, 4)))
    axis.text(11.9, CAP + 3.5, "cap: 200% a year", color=GRAY, fontsize=9.5, ha="right")
    axis.set_xlim(0, 12)
    axis.set_ylim(0, 215)
    axis.set_xticks(range(0, 13))
    axis.set_yticks(range(0, 201, 25))
    percent_axis(axis, "y")
    axis.set_xlabel(
        "utilisation u   (short: debt value ÷ (collateral + proceeds);   "
        "long: borrowed TAO ÷ sale value of the collateral)"
    )
    axis.set_ylabel("rate, a year")
    axis.set_title("Rate against utilisation: rate = min(cap, base × max(1, u))")
    axis.legend(loc="lower right", bbox_to_anchor=(1.0, 0.06))
    save(fig, "rate-vs-utilisation.png")


def figure_long_collateral():
    shares = np.linspace(0.06, 1.0, 941)
    covers = [cover_at_cap(share) for share in shares]
    multiples = np.array([cover["multiple"] for cover in covers])
    ltvs = np.array([100 * cover["ltv"] for cover in covers])
    fig, (left, right) = plt.subplots(1, 2, figsize=(11.0, 4.9))
    left.plot(100 * shares, multiples, color=ACCENT, linewidth=2.5)
    right.plot(100 * shares, ltvs, color=BLUE, linewidth=2.5)
    marks = {}
    for name, netuid in MARKS.items():
        s = SUBNETS[netuid]
        share = s["pool_alpha_share_pct"] / 100
        cover = cover_at_cap(share)
        lift = s["pool_tao"] * LIFT_CAP / (1.0 + LIFT_CAP)
        marks[name] = (share, lift, cover)
    line = {"arrowstyle": "-", "color": GRAY, "linewidth": 0.9}
    text_left = {"Chutes (subnet 64)": (55, 9.5), "Lium (subnet 51)": (33, 18.5)}
    text_right = {"Chutes (subnet 64)": (8, 52), "Lium (subnet 51)": (38, 4)}
    for name, (share, _lift, cover) in marks.items():
        left.scatter([100 * share], [cover["multiple"]], color=INK, s=38, zorder=5)
        left.annotate(
            f"{name}\npool holds {100 * share:.0f}% of the alpha\n"
            f"collateral {cover['multiple']:.1f} × the loan",
            xy=(100 * share, cover["multiple"]),
            xytext=text_left[name],
            arrowprops=line,
            fontsize=9,
        )
        right.scatter([100 * share], [100 * cover["ltv"]], color=INK, s=38, zorder=5)
        right.annotate(
            f"{name}\nloan-to-value {100 * cover['ltv']:.0f}%",
            xy=(100 * share, 100 * cover["ltv"]),
            xytext=text_right[name],
            arrowprops=line,
            fontsize=9,
        )
    for axis in (left, right):
        axis.set_xlim(0, 100)
        axis.set_xticks(range(0, 101, 10))
        percent_axis(axis, "x")
        axis.set_xlabel("share of the subnet's alpha that is in the pool")
    left.set_ylim(0, 35)
    left.set_ylabel("collateral value at the spot price ÷ borrowed TAO")
    left.set_title("Collateral a long must lock")
    right.set_ylim(0, 110)
    right.set_yticks(range(0, 101, 10))
    percent_axis(right, "y")
    right.set_ylabel("borrowed TAO ÷ collateral value at the spot price")
    right.set_title("Loan-to-value at the open")
    fig.suptitle(
        "A long at the 1% lift cap, launch settings, 50/50 pool. "
        f"Marks: mainnet pools at block {MAINNET_BLOCK:,}.",
        x=0.065,
        y=0.99,
        ha="left",
        fontsize=10,
        color=GRAY,
    )
    fig.tight_layout(w_pad=3.0, rect=(0, 0, 1, 0.97))
    save(fig, "long-collateral-vs-pool-share.png")
    return marks


def draw_box(axis, x, y, width, height, title, body, colour, *, fill="white"):
    axis.add_patch(
        FancyBboxPatch(
            (x, y),
            width,
            height,
            boxstyle="round,pad=0,rounding_size=1.1",
            linewidth=1.3,
            edgecolor=colour,
            facecolor=fill,
            zorder=2,
        )
    )
    axis.text(
        x + 1.6,
        y + height - 1.7,
        title,
        fontsize=9.3,
        fontweight="bold",
        color=colour,
        va="top",
        ha="left",
        zorder=3,
    )
    axis.text(
        x + 1.6,
        y + height - 4.9,
        body,
        fontsize=8.6,
        color=INK,
        va="top",
        ha="left",
        linespacing=1.38,
        zorder=3,
    )


def draw_arrow(axis, start, end, colour=INK, *, bend=0.0):
    axis.add_patch(
        FancyArrowPatch(
            start,
            end,
            arrowstyle="-|>",
            mutation_scale=11,
            linewidth=1.1,
            color=colour,
            connectionstyle=f"arc3,rad={bend}",
            zorder=1,
        )
    )


def box_height(body):
    """Height of a box in data units for a body of `n` lines, as on the V500 figure."""
    return 4.0 + 2.8 * (body.count("\n") + 1)


LANES = (
    {
        "name": "SHORT",
        "colour": ACCENT,
        "note": "a bet that the alpha price falls; the collateral is TAO   (btcli: lending short)",
        "first": (
            "1  open_short",
            "The chain lifts q alpha and L TAO out\nof the pool, then sells q alpha into\n"
            "it: proceeds P. The holder locks C.\nP, C and L stay in a custody account.",
        ),
        "second": (
            "2  While the short is open",
            "Once in each 6-hour window, at a random\nblock, interest is taken from C and\n"
            "burned. The short still owes all of q.\nC only falls.",
        ),
        "ends": (
            (
                "Close by the holder (close_short)",
                "Buys q back from the pool. The alpha and L go back into\n"
                "the pool; the holder is refunded the rest of P + C.\n"
                "All or nothing: refused if P + C cannot pay.",
            ),
            (
                "End after 7 days",
                "The chain makes the same full close at a random block of\n"
                "the next day. If it cannot, the short is overdue: top rate,\n"
                "and a new try after each interest charge.",
            ),
            (
                "Default",
                "A charge leaves C = 0 with interest due. P buys back what it\n"
                "can. The alpha, L and the TAO left go into the pool.\n"
                "Nothing is refunded to the holder.",
            ),
            (
                "Subnet removed",
                "The short pays what it would owe at a slow average price,\n"
                "plus L, into the subnet's pot, at most all of custody.\n"
                "The rest of custody goes back to the holder.",
            ),
        ),
    },
    {
        "name": "LONG",
        "colour": BLUE,
        "note": "a TAO loan from the pool against alpha collateral; the open does not move the price   (btcli: lending borrow)",
        "first": (
            "1  open_long",
            "The holder locks alpha A from their\nstake. The chain lifts L TAO and the\n"
            "matching alpha out of the pool and\npays L to the holder's free balance.",
        ),
        "second": (
            "2  While the long is open",
            "Once in each 6-hour window, at a random\nblock, the chain sells a little of A\n"
            "into the pool and burns the TAO.\nNothing is taken from the wallet.",
        ),
        "ends": (
            (
                "Close by the holder (close_long)",
                "The holder repays L from their free balance. L and the lifted\n"
                "alpha go back into the pool. What is left of A returns\n"
                "to the holder's stake.",
            ),
            (
                "Default, or end after 7 days",
                "A charge leaves no collateral, or the 7 days are over, at a\n"
                "random block. The pool keeps the collateral whose sale pays\n"
                "L, and the lifted alpha. The rest of A returns.\n"
                "The holder keeps L.",
            ),
            (
                "Subnet removed",
                "A counts as ordinary alpha in the split of the subnet's pot.\n"
                "The holder is paid that share less L.",
            ),
        ),
    },
    {
        "name": "BUYING LONG",
        "colour": GREEN,
        "note": "a long that spends the lifted TAO on alpha: a bet that the price rises   (btcli: lending long)",
        "first": (
            "1  open_buy_long",
            "The holder locks alpha A. The chain\nlifts L TAO and alpha out of the pool,\n"
            "then buys alpha with the L TAO. All of\nit is locked. No TAO is paid out.",
        ),
        "second": (
            "2  While the buying long is open",
            "Once in each 6-hour window, at a random\nblock, the chain sells a little locked\n"
            "alpha and burns the TAO. Nothing is\ntaken from the wallet.",
        ),
        "ends": (
            (
                "Close by the holder (close_buy_long)",
                "The chain sells locked alpha to put L back into the pool, with\n"
                "the lifted alpha. The rest returns to the holder's stake.\n"
                "No TAO is taken from the wallet.",
            ),
            (
                "Default, or end after 7 days",
                "The pool keeps the locked alpha whose sale pays L, and the\n"
                "lifted alpha. The rest returns to the holder's stake.",
            ),
            (
                "Subnet removed",
                "The locked alpha counts as ordinary alpha in the split of the\n"
                "pot. The holder is paid that share less L.",
            ),
        ),
    },
)

GAP = 1.4
LANE_HEAD = 5.0
LANE_GAP = 3.0


def lane_height(lane):
    ends = sum(box_height(body) for _, body in lane["ends"]) + (len(lane["ends"]) - 1) * GAP
    return LANE_HEAD + ends


def figure_lifecycle():
    width = 130.0
    footer = 6.0
    total = sum(lane_height(lane) for lane in LANES) + LANE_GAP * 2 * (len(LANES) - 1) + footer + 2
    fig, axis = plt.subplots(figsize=(width / 10.0, total / 10.0))
    axis.set_xlim(0, width)
    axis.set_ylim(-total, 0)
    axis.axis("off")
    top = -1.0
    for index, lane in enumerate(LANES):
        colour = lane["colour"]
        axis.text(0, top, lane["name"], fontsize=12.5, fontweight="bold", color=colour, va="top")
        name_width = 12.5 if lane["name"] != "BUYING LONG" else 21.0
        axis.text(name_width, top - 0.35, lane["note"], fontsize=9.5, color=GRAY, va="top")
        stack = sum(box_height(body) for _, body in lane["ends"]) + (len(lane["ends"]) - 1) * GAP
        stack_top = top - LANE_HEAD
        middle = stack_top - stack / 2
        first_height = max(16.5, box_height(lane["first"][1]) + 1.0)
        second_height = max(16.5, box_height(lane["second"][1]) + 1.0)
        draw_box(axis, 0, middle - first_height / 2, 33, first_height, *lane["first"], colour)
        draw_box(axis, 39, middle - second_height / 2, 34, second_height, *lane["second"], colour)
        draw_arrow(axis, (33, middle), (39, middle), colour)
        y = stack_top
        for title, body in lane["ends"]:
            height = box_height(body)
            y -= height
            draw_box(axis, 80, y, 50, height, title, body, INK, fill=PALE)
            draw_arrow(axis, (73, middle), (80, y + height / 2), INK)
            y -= GAP
        bottom = stack_top - stack
        if index < len(LANES) - 1:
            divider = bottom - LANE_GAP
            axis.plot([0, width], [divider, divider], color=LIGHT, linewidth=1.2)
            top = divider - LANE_GAP
        else:
            top = bottom
    axis.text(
        0,
        top - 3.2,
        "Launch settings: one interest charge in each window of 1,800 blocks (6 hours), a position ends after 50,400 blocks "
        "(7 days). Collateral is fixed at the open: there is no top-up.",
        fontsize=9,
        color=GRAY,
        va="top",
    )
    save(fig, "position-lifecycle.png")


def worked_examples(marks):
    """Prints the numbers the release page quotes."""
    print("\n== base rate")
    for root_value in (0.0, 0.05, 0.09, 0.133135, 0.25, 0.50, 0.96, 1.0):
        print(f"root {100 * root_value:6.2f}%  y {200 * root_value:6.2f}%  base {float(base_rate(root_value)):6.2f}%")

    print("\n== lift-funded short example: pool 50,000 TAO / 500,000 alpha, q = 5,000 alpha, no swap fee")
    pool_tao, pool_alpha, q = 50_000.0, 500_000.0, 5_000.0
    spot = pool_tao / pool_alpha
    lifted_tao = q * pool_tao / pool_alpha
    tao_after_lift, alpha_after_lift = pool_tao - lifted_tao, pool_alpha - q
    proceeds = tao_after_lift * q / (alpha_after_lift + q)
    cover = SHORT_COVER * max(proceeds, q * spot)
    collateral = cover - proceeds
    tao_after, alpha_after = tao_after_lift - proceeds, alpha_after_lift + q
    spot_after = tao_after / alpha_after
    debt = q * spot_after
    per_charge = debt * (APR / 100) * CHARGE_INTERVAL_BLOCKS / BLOCKS_PER_YEAR
    per_week = debt * (APR / 100) * MAX_DURATION_BLOCKS / BLOCKS_PER_YEAR
    print(f"spot {spot:.4f}  lifted L {lifted_tao:.2f}  proceeds P {proceeds:.2f}  cover {cover:.2f}  min collateral C {collateral:.2f}")
    print(f"pool after: {tao_after:.2f} TAO / {alpha_after:.0f} alpha, spot {spot_after:.5f}  debt value {debt:.2f}  u {debt / cover:.3f}")
    print(f"interest per charge {per_charge:.4f} TAO, per 7 days {per_week:.3f} TAO (at 18%)")
    custody = proceeds + collateral
    for move in (-0.20, 0.0, 0.30):
        product = tao_after * alpha_after
        price = spot_after * (1 + move)
        alpha_now = (product / price) ** 0.5
        tao_now = product / alpha_now
        cost = tao_now * q / (alpha_now - q)
        refund = custody - per_week - cost
        print(
            f"price {100 * move:+.0f}% -> {price:.5f}: buy-back {cost:.2f}  "
            f"refund {refund:.2f}  result {refund - collateral:+.2f} TAO"
        )
    product = tao_after * alpha_after
    low, high = spot_after, spot_after * 50
    for _ in range(200):
        mid = (low + high) / 2
        alpha_now = (product / mid) ** 0.5
        cost = (product / alpha_now) * q / (alpha_now - q)
        if cost > custody:
            high = mid
        else:
            low = mid
    print(f"close refused above a spot price of about {low:.4f} ({low / spot:.2f} x the price at the open; {low / spot_after:.2f} x the price after the sale)")

    print("\n== long example: pool 50,000 TAO / 500,000 alpha, 1,400,000 alpha outside, L = 100 TAO")
    example = long_cover(50_000.0, 500_000.0, 1_900_000.0, 100.0)
    for key, value in example.items():
        print(f"{key:18s} {value:,.4f}")
    interest_charge = 100.0 * (APR / 100) * CHARGE_INTERVAL_BLOCKS / BLOCKS_PER_YEAR
    interest_week = 100.0 * (APR / 100) * MAX_DURATION_BLOCKS / BLOCKS_PER_YEAR
    print(f"interest per charge {interest_charge:.4f} TAO (~{interest_charge / 0.1:.3f} alpha), per 7 days {interest_week:.4f} TAO (~{interest_week / 0.1:.2f} alpha)")
    cap_week = 100.0 * (CAP / 100) * MAX_DURATION_BLOCKS / BLOCKS_PER_YEAR
    print(f"most interest in 7 days at the cap {cap_week:.4f} TAO")
    # No repayment: the pool keeps the least collateral whose sale pays L (price unchanged).
    pool_t, pool_a = 50_000.0, 500_000.0
    lifted_a = 100.0 * pool_a / pool_t
    t_after, a_after = pool_t - 100.0, pool_a - lifted_a
    # pool gets back lifted alpha first? sale of x alpha into the pool after the lift
    x = a_after * 100.0 / (t_after + 100.0 - 100.0 + 0.0) if False else None
    sale_alpha = a_after * 100.0 / (t_after - 100.0) if t_after > 100.0 else None
    print(f"alpha whose sale into the lifted pool pays 100 TAO: {sale_alpha:,.2f}")

    print("\n== buying long example: same pool, L = 100 TAO")
    t_lift, a_lift = pool_t - 100.0, pool_a - lifted_a
    bought = a_lift * 100.0 / (t_lift + 100.0)
    t_pool, a_pool = t_lift + 100.0, a_lift - bought
    print(f"lifted alpha {lifted_a:.1f}; the 100 TAO buys {bought:.2f} alpha; pool {t_pool:.1f} TAO / {a_pool:.2f} alpha, spot {t_pool / a_pool:.5f} ({100 * (t_pool / a_pool / 0.1 - 1):.2f}% above 0.1)")
    for move in (0.0, 0.20):
        product = t_pool * a_pool
        price = (t_pool / a_pool) * (1 + move)
        a_now = (product / price) ** 0.5
        t_now = product / a_now
        # alpha x sold into the pool paying 100 TAO: t_now * x / (a_now + x) = 100
        x = 100.0 * a_now / (t_now - 100.0)
        print(f"price {100 * move:+.0f}%: sale of {x:.2f} alpha pays 100 TAO; holder keeps {bought - x:+.2f} alpha of the bought alpha (before interest {interest_week / price:.2f} alpha)")

    print(f"\n== mainnet pools at block {MAINNET_BLOCK:,}, lift at the 1% cap")
    for name, (share, lift, cover_) in marks.items():
        print(
            f"{name}: pool share {100 * share:.2f}%  lift {lift:,.1f} TAO  "
            f"collateral value {cover_['collateral_value'] * lift:,.0f} TAO  multiple {cover_['multiple']:.2f}  LTV {100 * cover_['ltv']:.1f}%"
        )
    print("\n== LTV at the cap by pool share")
    for share in (0.10, 0.14, 0.20, 0.25, 0.30, 0.40, 0.50, 0.75, 1.0):
        cover_ = cover_at_cap(share)
        print(f"share {100 * share:5.1f}%  multiple {cover_['multiple']:6.2f}  LTV {100 * cover_['ltv']:5.1f}%")
    rates = sorted(s["base_rate_pct"] for s in SUBNETS.values())
    ltvs = sorted(s["long_ltv_max_pct"] for s in SUBNETS.values() if s["long_ltv_max_pct"] is not None)
    print(f"\nsnapshot block {MAINNET_BLOCK:,}: {len(SUBNETS)} subnets")
    print(f"base rate: min {rates[0]:.2f}%, median {np.median(rates):.2f}%, max {rates[-1]:.2f}%, {sum(r >= 100 for r in rates)} at 100% or more")
    print(f"long loan-to-value at the largest loan: {len(ltvs)} subnets, min {ltvs[0]:.2f}%, median {np.median(ltvs):.2f}%, max {ltvs[-1]:.2f}%")


def main():
    figure_base_rate()
    figure_utilisation()
    marks = figure_long_collateral()
    figure_lifecycle()
    worked_examples(marks)


if __name__ == "__main__":
    main()
