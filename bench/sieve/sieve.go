package main

import (
	"fmt"
	"os"
	"strconv"
)

func main() {
	n, _ := strconv.Atoi(os.Args[1])
	prime := make([]bool, n+1)
	for i := range prime {
		prime[i] = true
	}
	for i := 2; i*i <= n; i++ {
		if prime[i] {
			for j := i * i; j <= n; j += i {
				prime[j] = false
			}
		}
	}
	count := 0
	for k := 2; k <= n; k++ {
		if prime[k] {
			count++
		}
	}
	fmt.Println(count)
}
