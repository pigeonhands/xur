def main():
    sum = 0
    for i in range(5000000):
        sum = (sum + i) % 1000000007
    print("sum =", sum)


main()
