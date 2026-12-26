"""Building a list one append at a time, then looping over it."""


def main():
    xs = []
    for i in range(2000000):
        xs.append(i)
    total = 0
    for x in xs:
        total = (total + x) % 1000000007
    print(f"sum = {total}")


if __name__ == "__main__":
    main()
