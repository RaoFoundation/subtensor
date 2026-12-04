# /// script
# requires-python = ">=3.10"
# dependencies = ["matplotlib>=3.9", "numpy>=1.26"]
# ///
"""Draws the figures of the V500 release page (lending: shorts and longs).

Run from the repository root:

    uv run website/apps/bittensor-website/scripts/release-v500-figures.py

It writes four PNG files into
`website/apps/bittensor-website/public/images/content/v500-lending/`:

- `base-rate-vs-root-proportion.png`
- `rate-vs-utilisation.png`
- `long-collateral-vs-pool-share.png`
- `position-lifecycle.png`

and prints the numbers the page quotes. The formulas are the ones of
`docs/lending/SPEC-v2.3.md` (section 7) and `docs/lending/SPEC-longs.md` (sections 4 and 7),
in floating point. The chain computes them in fixed point and rounds in the pool's favour.
"""

from __future__ import annotations

from pathlib import Path

import matplotlib

matplotlib.use("Agg")

import matplotlib.pyplot as plt
import numpy as np
from matplotlib.patches import FancyArrowPatch, FancyBboxPatch

OUT = Path(__file__).resolve().parent.parent / "public/images/content/v500-lending"

# Launch parameters (docs/lending/SPEC-v2.3.md section 12, SPEC-longs.md section 14).
APR = 20.0  # apr_bps = 2,000
MARGIN = 5.0  # yield_margin_bps = 500
CAP = 200.0  # rate_cap_bps = 20,000
BLOCKS_PER_YEAR = 2_628_000
MAX_DURATION_BLOCKS = 50_400
CHARGE_INTERVAL_BLOCKS = 1_800
LIFT_CAP = 0.01  # max_long_share_bps = 100
SHORT_COVER = 4.0  # cover_bps = 40,000

# Mainnet pools at finalized block 9,649,540 (2026-12-04 UTC), in alpha and TAO.
# `supply` is the chain's alpha issuance of the subnet: pool alpha plus alpha outside the pool.
MAINNET_BLOCK = 9_649_540
MAINNET_POOLS = {
    "Chutes (subnet 64)": {
        "pool_tao": 188_097.529,
        "pool_alpha": 3_235_900.679,
        "supply": 6_851_433.732,
    },
    "Lium (subnet 51)": {
        "pool_tao": 185_415.250,
        "pool_alpha": 1_670_002.611,
        "supply": 6_550_655.259,
    },
}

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
    """`min(cap, max(apr, y + margin))` with `y = 2 x root proportion`, in percent a year."""
    staker_yield = 200.0 * np.asarray(root_proportion, dtype=float)
    return np.minimum(CAP, np.maximum(APR, staker_yield + MARGIN))


def rate(base, utilisation):
    """`min(cap, base x max(1, u))`, in percent a year."""
    return np.minimum(CAP, base * np.maximum(1.0, np.asarray(utilisation, dtype=float)))


def long_cover(pool_tao, pool_alpha, supply, lift_tao, *, alpha_weight=0.5):
    """The dump cover of a long (SPEC-longs.md section 4), at launch parameters.

    Returns the alpha the holder must lock, the two parts of the cover and the loan-to-value
    at the spot price. `None` if no amount of alpha covers the lift.
    """
    tao_weight = 1.0 - alpha_weight
    share = lift_tao / pool_tao
    lifted_alpha = lift_tao * pool_alpha / pool_tao
    tao_after = pool_tao - lift_tao
    alpha_after = pool_alpha - lifted_alpha
    dump = supply * (1.0 - (1.0 - share) ** (1.0 / alpha_weight))
    interest = lift_tao * (CAP / 100.0) * MAX_DURATION_BLOCKS / BLOCKS_PER_YEAR
    collateral = max(dump - lifted_alpha, 0.0)
    headroom = 0.0
    # The headroom reads the pool as it is with all the alpha but this long's in it, so it
    # depends on the collateral. The amount settles in a few rounds.
    for _ in range(200):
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
    print(f"wrote {path.relative_to(OUT.parents[3])}")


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
        label="base rate = min(200%, max(20%, y + 5 points))",
    )
    floor_end = (APR - MARGIN) / 2.0
    cap_start = (CAP - MARGIN) / 2.0
    axis.axvspan(0, floor_end, color=PALE, zorder=0)
    axis.axvspan(cap_start, 100, color=PALE, zorder=0)
    line = {"arrowstyle": "-", "color": GRAY, "linewidth": 0.9}
    axis.annotate(
        "floor: 20% a year,\nup to a root proportion of 7.5%",
        xy=(floor_end / 2, APR + 1.5),
        xytext=(3.5, 92),
        arrowprops=line,
        fontsize=9.5,
    )
    axis.annotate(
        "cap: 200% a year,\nfrom a root proportion of 97.5%",
        xy=(98.7, CAP + 1.5),
        xytext=(52, 186),
        arrowprops=line,
        fontsize=9.5,
        va="center",
    )
    for root_value, text_at in ((0.1283, (17, 16)), (0.96, (70, 118))):
        value = float(base_rate(root_value))
        axis.scatter([100 * root_value], [value], color=INK, s=34, zorder=5)
        axis.annotate(
            f"root proportion {100 * root_value:g}%\nbase rate {value:.2f}%",
            xy=(100 * root_value, value),
            xytext=text_at,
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
    cases = (
        (0.05, ACCENT),
        (0.1283, BLUE),
        (0.25, GREEN),
        (0.50, AMBER),
    )
    for root_value, colour in cases:
        base = float(base_rate(root_value))
        label = f"root proportion {100 * root_value:g}%: base rate {base:g}%"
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
    for name, pool in MAINNET_POOLS.items():
        lift = pool["pool_tao"] * LIFT_CAP / (1.0 + LIFT_CAP)
        cover = long_cover(pool["pool_tao"], pool["pool_alpha"], pool["supply"], lift)
        share = pool["pool_alpha"] / pool["supply"]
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
        "A long at the 1% lift cap, launch parameters, 50/50 pool. "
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


def figure_lifecycle():
    # Data units: 124 wide and 104 high, on a canvas of the same shape.
    fig, axis = plt.subplots(figsize=(12.4, 10.4))
    axis.set_xlim(0, 124)
    axis.set_ylim(-14, 90)
    axis.axis("off")

    def lane(top, name, colour, note, first, second, ends):
        """One row of the diagram: the open, the open position and the ways it ends. Each
        end is `(title, body, height)`. Returns the lowest point it drew."""
        axis.text(0, top, name, fontsize=12.5, fontweight="bold", color=colour, va="top")
        axis.text(12.5, top - 0.35, note, fontsize=9.5, color=GRAY, va="top")
        gap = 1.4
        stack = sum(height for _, _, height in ends) + (len(ends) - 1) * gap
        stack_top = top - 5.0
        middle = stack_top - stack / 2
        height = 16.5
        draw_box(axis, 0, middle - height / 2, 31, height, first[0], first[1], colour)
        draw_box(axis, 37, middle - height / 2, 33, height, second[0], second[1], colour)
        draw_arrow(axis, (31, middle), (37, middle), colour)
        y = stack_top
        for title, body, end_height in ends:
            y -= end_height
            draw_box(axis, 78, y, 46, end_height, title, body, INK, fill=PALE)
            draw_arrow(axis, (70, middle), (78, y + end_height / 2), INK)
            y -= gap
        return stack_top - stack

    bottom = lane(
        89.0,
        "SHORT",
        ACCENT,
        "a bet that the alpha price falls; the collateral is TAO",
        (
            "1  open_short",
            "The chain mints q alpha and sells\nit into the pool: proceeds P.\n"
            "The holder locks collateral C.\nP + C stay in a custody account.",
        ),
        (
            "2  While the short is open",
            "A check-up every 6 hours takes\ninterest from C. The interest buys\n"
            "alpha from the pool, and that alpha\nis burned. q does not change.",
        ),
        (
            (
                "Close by the holder (close_short)",
                "Buys q back with P + C, burns it, refunds the rest.\n"
                "All or nothing: refused if P + C cannot pay.",
                9.6,
            ),
            (
                "Expiry after 7 days",
                "The chain makes the same full close. If it cannot,\n"
                "the short is overdue: top rate, retry at each check-up.",
                9.6,
            ),
            (
                "Default",
                "A check-up leaves C = 0 with interest due. P buys back\n"
                "what it can. TAO it does not spend goes into the pool.\n"
                "Nothing is refunded. The rest of q is residual alpha.",
                12.4,
            ),
            (
                "Subnet dissolved",
                "Pays q × SubnetMovingPrice into the subnet's pot.\n"
                "The rest of custody goes back to the holder.",
                9.6,
            ),
        ),
    )
    divider = bottom - 3.0
    axis.plot([0, 124], [divider, divider], color=LIGHT, linewidth=1.2)
    bottom = lane(
        divider - 3.0,
        "LONG",
        BLUE,
        "a TAO loan from the pool against alpha collateral; the open does not move the price",
        (
            "1  open_long",
            "The holder locks alpha A from\ntheir stake. The chain lifts L TAO\n"
            "and matching alpha out of the\npool and pays L to the holder.",
        ),
        (
            "2  While the long is open",
            "A check-up every 6 hours sells a\nlittle of A into the pool and burns\n"
            "the TAO the sale pays. Nothing is\ntaken from the holder's wallet.",
        ),
        (
            (
                "Close by the holder (close_long)",
                "The holder repays L. The lift goes back into the pool.\n"
                "What is left of A returns to the holder's stake.",
                9.6,
            ),
            (
                "Default, or expiry after 7 days",
                "A check-up leaves no collateral, or the 7 days are over.\n"
                "The pool keeps the collateral whose sale pays L, and the\n"
                "lifted alpha. The rest of A returns. The holder keeps L.",
                12.4,
            ),
            (
                "Subnet dissolved",
                "A takes its share of the subnet's pot, as stake does.\n"
                "The holder is paid that share less L, in TAO.",
                9.6,
            ),
        ),
    )
    axis.text(
        0,
        bottom - 3.2,
        "Launch values: a check-up every 1,800 blocks (6 hours), expiry after 50,400 blocks "
        "(7 days). Collateral is fixed at the open: there is no top-up.",
        fontsize=9,
        color=GRAY,
        va="top",
    )
    save(fig, "position-lifecycle.png")


def worked_examples(marks):
    """Prints the numbers the release page quotes."""
    print("\n== base rate")
    for root_value in (0.0, 0.05, 0.075, 0.1283, 0.25, 0.50, 0.96, 0.975, 1.0):
        print(f"root {100 * root_value:6.2f}%  y {200 * root_value:6.2f}%  base {float(base_rate(root_value)):6.2f}%")

    print("\n== short example: pool 50,000 TAO / 500,000 alpha, q = 5,000 alpha, no swap fee")
    pool_tao, pool_alpha, q = 50_000.0, 500_000.0, 5_000.0
    spot = pool_tao / pool_alpha
    proceeds = pool_tao * q / (pool_alpha + q)
    cover = SHORT_COVER * max(proceeds, q * spot)
    collateral = cover - proceeds
    tao_after, alpha_after = pool_tao - proceeds, pool_alpha + q
    spot_after = tao_after / alpha_after
    debt = q * spot_after
    per_checkup = debt * (APR / 100) * CHARGE_INTERVAL_BLOCKS / BLOCKS_PER_YEAR
    per_week = debt * (APR / 100) * MAX_DURATION_BLOCKS / BLOCKS_PER_YEAR
    print(f"spot {spot:.4f}  proceeds P {proceeds:.2f}  cover {cover:.2f}  min collateral C {collateral:.2f}")
    print(f"spot after sale {spot_after:.5f}  debt value {debt:.2f}  u {debt / cover:.3f}")
    print(f"interest per check-up {per_checkup:.4f} TAO, per 7 days {per_week:.3f} TAO (at 20%)")
    for move in (-0.20, 0.0, 0.30):
        # Another trader moves the price by `move`; the pool keeps its product.
        product = tao_after * alpha_after
        price = spot_after * (1 + move)
        alpha_now = (product / price) ** 0.5
        tao_now = product / alpha_now
        cost = tao_now * q / (alpha_now - q)
        refund = proceeds + collateral - per_week - cost
        print(
            f"price {100 * move:+.0f}% -> {price:.5f}: buy-back {cost:.2f}  "
            f"refund {refund:.2f}  result {refund - collateral:+.2f} TAO"
        )
    # The price at which P + C no longer pays for the buy-back (ignoring interest).
    product = tao_after * alpha_after
    low, high = spot_after, spot_after * 50
    for _ in range(200):
        mid = (low + high) / 2
        alpha_now = (product / mid) ** 0.5
        cost = (product / alpha_now) * q / (alpha_now - q)
        if cost > cover:
            high = mid
        else:
            low = mid
    print(f"close refused above a spot price of about {low:.4f} ({low / spot:.2f} x the price at the open)")

    print("\n== long example: pool 50,000 TAO / 500,000 alpha, 1,400,000 alpha outside, L = 100 TAO")
    example = long_cover(50_000.0, 500_000.0, 1_900_000.0, 100.0)
    for key, value in example.items():
        print(f"{key:18s} {value:,.4f}")
    interest_checkup = 100.0 * (APR / 100) * CHARGE_INTERVAL_BLOCKS / BLOCKS_PER_YEAR
    interest_week = 100.0 * (APR / 100) * MAX_DURATION_BLOCKS / BLOCKS_PER_YEAR
    print(f"interest per check-up {interest_checkup:.4f} TAO (~{interest_checkup / 0.1:.3f} alpha), per 7 days {interest_week:.4f} TAO (~{interest_week / 0.1:.2f} alpha)")
    cap_week = 100.0 * (CAP / 100) * MAX_DURATION_BLOCKS / BLOCKS_PER_YEAR
    print(f"most interest in 7 days at the cap {cap_week:.4f} TAO")

    print(f"\n== mainnet pools at block {MAINNET_BLOCK:,}, lift at the 1% cap")
    for name, (share, lift, cover_) in marks.items():
        print(
            f"{name}: pool share {100 * share:.2f}%  lift {lift:,.1f} TAO  "
            f"collateral {cover_['collateral']:,.0f} alpha = {cover_['collateral_value']:,.0f} TAO  "
            f"multiple {cover_['multiple']:.2f}  LTV {100 * cover_['ltv']:.1f}%  "
            f"(dump {cover_['dump']:,.0f}, headroom {cover_['headroom']:,.0f}, lifted {cover_['lifted_alpha']:,.0f})"
        )
    print("\n== LTV at the cap by pool share")
    for share in (0.10, 0.14, 0.20, 0.25, 0.30, 0.40, 0.50, 0.75, 1.0):
        cover_ = cover_at_cap(share)
        print(f"share {100 * share:5.1f}%  multiple {cover_['multiple']:6.2f}  LTV {100 * cover_['ltv']:5.1f}%")


def main():
    figure_base_rate()
    figure_utilisation()
    marks = figure_long_collateral()
    figure_lifecycle()
    worked_examples(marks)


if __name__ == "__main__":
    main()
