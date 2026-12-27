def main():
    sum = 0
    for i in range(2000):
        for j in range(2000):
            sum = (sum + i * j) % 1000000007
    print("sum =", sum)


main()
