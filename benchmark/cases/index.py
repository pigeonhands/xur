"""List indexing: one element read and one written each round."""


def main():
    xs = [1, 2, 3, 4, 5, 6, 7, 8]
    i = 0
    total = 0
    while i < 3000000:
        total = (total + xs[i % 8]) % 1000000007
        xs[i % 8] = i % 100
        i = i + 1
    print(f"sum = {total}")


if __name__ == "__main__":
    main()
