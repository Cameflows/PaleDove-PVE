// Package ksm manages Linux Kernel Samepage Merging for an entire PVE host.
package ksm

import (
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
)

type Instruction struct {
	Enabled *bool `json:"enabled"`
}

type Status struct {
	Supported    bool   `json:"supported"`
	Run          int    `json:"run"`
	PagesSharing uint64 `json:"pagesSharing"`
	SavedBytes   uint64 `json:"savedBytes"`
	FullScans    uint64 `json:"fullScans"`
	Error        string `json:"error,omitempty"`
}

type Controller struct {
	root      string
	lastError string
}

func New() *Controller { return &Controller{root: "/sys/kernel/mm/ksm"} }

func (c *Controller) read(key string) (uint64, error) {
	data, err := os.ReadFile(filepath.Join(c.root, key))
	if err != nil {
		return 0, err
	}
	return strconv.ParseUint(strings.TrimSpace(string(data)), 10, 64)
}

func (c *Controller) Status() Status {
	run, err := c.read("run")
	if os.IsNotExist(err) {
		return Status{}
	}
	if err != nil {
		return Status{Error: err.Error()}
	}
	s := Status{Supported: true, Run: int(run), Error: c.lastError}
	s.PagesSharing, err = c.read("pages_sharing")
	if err != nil && s.Error == "" {
		s.Error = err.Error()
	}
	s.SavedBytes = s.PagesSharing * uint64(os.Getpagesize())
	s.FullScans, _ = c.read("full_scans")
	return s
}

// Apply is called only on verified heartbeats. Nil hands control back to
// the host. Never force unmerging (run=2) or interrupt an unmerge in progress.
func (c *Controller) Apply(in *Instruction) {
	c.lastError = ""
	if in == nil || in.Enabled == nil {
		return
	}
	run, err := c.read("run")
	if err != nil {
		if !os.IsNotExist(err) {
			c.lastError = err.Error()
		}
		return
	}
	if run > 1 {
		return
	}
	var want uint64
	if *in.Enabled {
		want = 1
	}
	if run == want {
		return
	}
	file, err := os.OpenFile(filepath.Join(c.root, "run"), os.O_WRONLY, 0)
	if err != nil {
		c.lastError = err.Error()
		return
	}
	_, err = fmt.Fprintf(file, "%d\n", want)
	closeErr := file.Close()
	if err == nil {
		err = closeErr
	}
	if err == nil {
		var got uint64
		got, err = c.read("run")
		if err == nil && got != want {
			err = fmt.Errorf("KSM run=%d, expected %d", got, want)
		}
	}
	if err != nil {
		c.lastError = err.Error()
	}
}
