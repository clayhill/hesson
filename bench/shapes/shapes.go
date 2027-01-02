package main

import (
	"fmt"
	"os"
	"strconv"
)

type Shape interface {
	area() int
	grow(n int)
}

type Square struct{ side int }

func (s *Square) area() int  { return s.side * s.side }
func (s *Square) grow(n int) { s.side += n }

type Rect struct{ width, height int }

func (r *Rect) area() int  { return r.width * r.height }
func (r *Rect) grow(n int) { r.width += n }

type Triangle struct{ base, height int }

func (t *Triangle) area() int  { return t.base * t.height / 2 }
func (t *Triangle) grow(n int) { t.height += n }

func main() {
	n, _ := strconv.Atoi(os.Args[1])
	shapes := make([]Shape, 3000)
	for i := range shapes {
		switch i * 7 % 3 {
		case 0:
			shapes[i] = &Square{i % 10}
		case 1:
			shapes[i] = &Rect{i % 10, i % 7}
		default:
			shapes[i] = &Triangle{i % 9, i % 11}
		}
	}
	total := 0
	for i := 0; i < n; i++ {
		for _, s := range shapes {
			if i%100 == 0 {
				s.grow(1)
			}
			total += s.area()
		}
	}
	fmt.Println(total)
}
