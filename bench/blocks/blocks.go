package main

import (
	"fmt"
	"os"
	"strconv"
)

func apply(list []int, f func(int) int) []int {
	out := make([]int, 0, len(list))
	for _, n := range list {
		out = append(out, f(n))
	}
	return out
}

func filter(list []int, f func(int) bool) []int {
	out := []int{}
	for _, n := range list {
		if f(n) {
			out = append(out, n)
		}
	}
	return out
}

func main() {
	rounds, _ := strconv.Atoi(os.Args[1])
	numbers := make([]int, 1000)
	for i := range numbers {
		numbers[i] = i + 1
	}
	total := 0
	for i := 0; i < rounds; i++ {
		a := apply(numbers, func(n int) int { return n*3 + i })
		b := filter(a, func(n int) bool { return n%2 == 0 })
		c := filter(b, func(n int) bool { return n%5 != 0 })
		for _, n := range c {
			total += n
		}
	}
	fmt.Println(total)
}
