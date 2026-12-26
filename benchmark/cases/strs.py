"""Short strings: join two, compare the result, take its length."""


def main():
    # Variables, or the compiler would join the two literals once.
    left = "ab"
    right = "cd"
    i = 0
    n = 0
    while i < 1000000:
        s = left + right
        if s == "abcd":
            n = n + len(s)
        i = i + 1
    print(f"n = {n}")


if __name__ == "__main__":
    main()
