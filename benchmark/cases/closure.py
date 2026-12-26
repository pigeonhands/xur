"""Closure calls: one call each round of a lambda with a captured variable."""


def main():
    k = 3
    f = lambda x: x * k + 1
    i = 0
    total = 0
    while i < 2000000:
        total = (total + f(i)) % 1000000007
        i = i + 1
    print(f"sum = {total}")


if __name__ == "__main__":
    main()
