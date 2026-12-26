"""Float arithmetic beside an integer loop counter."""


def main():
    i = 0
    x = 0.5
    while i < 3000000:
        x = x * 0.999 + 0.25
        i = i + 1
    print("x =", "true" if x > 1.0 else "false")


if __name__ == "__main__":
    main()
