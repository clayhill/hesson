package main

import (
	"fmt"
	"os"
	"strconv"
)

func main() {
	there := make(chan int, 1)
	back := make(chan int, 1)
	n, _ := strconv.Atoi(os.Args[1])
	go func() {
		for i := 0; i < n; i++ {
			back <- <-there + 1
		}
	}()
	x := 0
	for i := 0; i < n; i++ {
		there <- x
		x = <-back
	}
	fmt.Println(x)
}
