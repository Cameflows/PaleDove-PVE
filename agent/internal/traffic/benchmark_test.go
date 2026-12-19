package traffic

import (
	"context"
	"fmt"
	"testing"
)

func BenchmarkExclusionPrefixes(b *testing.B) {
	for _, n := range []int{100, 1000, 4000} {
		b.Run(fmt.Sprint(n), func(b *testing.B) {
			addresses := make([]string, 0, n)
			for i := 0; i < n/2; i++ {
				addresses = append(addresses, fmt.Sprintf("11.1.%d.%d", i/256, i%256), fmt.Sprintf("2606:4700::%x", i+1))
			}
			b.ReportAllocs()
			b.ResetTimer()
			for i := 0; i < b.N; i++ {
				if _, _, err := exclusionPrefixes(addresses); err != nil {
					b.Fatal(err)
				}
			}
		})
	}
}

func BenchmarkStableCollection(b *testing.B) {
	c := New()
	state := fixtureState()
	calls, writes := 0, 0
	c.run = func(_ context.Context, input string, args ...string) ([]byte, error) {
		calls++
		if input != "" {
			writes++
		}
		return state, nil
	}
	devices := []device{{"vm1", "eth0", "tap0", "ptest"}}
	collect := func() {
		if _, err := c.collectDevices(context.Background(), devices, nil); err != nil {
			b.Fatal(err)
		}
	}
	collect()
	calls, writes = 0, 0
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		collect()
	}
	b.ReportMetric(float64(calls)/float64(b.N), "nft/op")
	b.ReportMetric(float64(writes)/float64(b.N), "writes/op")
}
