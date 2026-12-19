package ksm

import (
	"os"
	"path/filepath"
	"testing"
)

func TestKSMControlAndReporting(t *testing.T) {
	c := &Controller{root: t.TempDir()}
	on, off := true, false
	c.Apply(&Instruction{&on})
	if c.Status().Supported {
		t.Fatal("missing sysfs should stay unsupported")
	}
	put := func(k, value string) {
		if err := os.WriteFile(filepath.Join(c.root, k), []byte(value+"\n"), 0600); err != nil {
			t.Fatal(err)
		}
	}
	put("run", "0")
	put("pages_sharing", "42")
	put("full_scans", "7")
	c.Apply(&Instruction{&on})
	c.Apply(nil)
	c.Apply(&Instruction{})
	s := c.Status()
	if !s.Supported || s.Run != 1 || s.SavedBytes != uint64(42*os.Getpagesize()) || s.FullScans != 7 || s.Error != "" {
		t.Fatalf("unexpected status %+v", s)
	}
	c.Apply(&Instruction{&off})
	if c.Status().Run != 0 {
		t.Fatal("expected scanning to stop")
	}
	put("run", "2")
	c.Apply(&Instruction{&on})
	if c.Status().Run != 2 {
		t.Fatal("must leave unmerge alone")
	}
	put("run", "invalid")
	c.Apply(&Instruction{&off})
	if c.Status().Error == "" {
		t.Fatal("expected malformed sysfs to be reported")
	}
}
