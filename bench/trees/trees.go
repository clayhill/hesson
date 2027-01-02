package main

import (
	"fmt"
	"os"
	"strconv"
)

type Tree struct {
	left, right *Tree
}

func (t *Tree) count() int {
	n := 1
	if t.left != nil {
		n += t.left.count()
	}
	if t.right != nil {
		n += t.right.count()
	}
	return n
}

func build(depth int) *Tree {
	if depth == 0 {
		return &Tree{}
	}
	return &Tree{build(depth - 1), build(depth - 1)}
}

func main() {
	depth, _ := strconv.Atoi(os.Args[1])
	long := build(depth)
	total := 0
	for i := 0; i < 40; i++ {
		total += build(depth - 4).count()
	}
	fmt.Println(total + long.count())
}
