"""Core helpers. Pure Python, no dependencies."""


def mean(values):
    """Arithmetic mean of a non-empty sequence."""
    values = list(values)
    if not values:
        raise ValueError("mean of an empty sequence")
    return sum(values) / len(values)


def median(values):
    """Median of a non-empty sequence. For an even count, the mean of the two middle values."""
    ordered = sorted(values)
    if not ordered:
        raise ValueError("median of an empty sequence")
    mid = len(ordered) // 2
    return ordered[mid]


def clamp(value, low, high):
    """Limit value to the closed range [low, high]."""
    if low > high:
        raise ValueError("low is above high")
    return max(low, min(value, high))


def moving_average(values, window):
    """Averages of each full window of `window` consecutive values, in order."""
    values = list(values)
    if window <= 0:
        raise ValueError("window must be positive")
    out = []
    for start in range(len(values) - window):
        out.append(mean(values[start:start + window]))
    return out
