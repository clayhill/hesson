package main

import (
	"fmt"
	"os"
	"sort"
	"strconv"
)

type Person struct {
	name string
	age  int
}

func main() {
	n, _ := strconv.Atoi(os.Args[1])
	seed := 42
	people := make([]*Person, n)
	for i := range people {
		seed = (seed*1103515245 + 12345) % 2147483648
		people[i] = &Person{fmt.Sprintf("p%d", seed%1000003), seed / 65536 % 90}
	}
	byage := append([]*Person{}, people...)
	sort.Slice(byage, func(i, j int) bool { return byage[i].age < byage[j].age })
	byname := append([]*Person{}, people...)
	sort.Slice(byname, func(i, j int) bool { return byname[i].name < byname[j].name })
	fmt.Println(byage[0].age)
	fmt.Println(byage[n-1].age)
	fmt.Println(byname[0].name)
	fmt.Println(byname[n-1].name)
}
