"""Tight numeric loop — stresses loop + integer arithmetic.

Kept modular so the running sum stays within i64 (matching xur): this compares
interpreter speed, not Python's arbitrary-precision int semantics.
"""


def main():
    i = 0
    total = 0
    while i < 5000000:
        total = (total + i * i) % 1000000007
        i += 1
    print(f"sum = {total}")


if __name__ == "__main__":
    main()
