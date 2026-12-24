<?php
declare(strict_types=1);

// Offline PHPUnit smoke fixture: test discovery, assertions, expectException, data providers, summary.
class AssertionFailed extends RuntimeException {}

abstract class MiniTestCase {
    private ?string $expectedException = null;

    protected function assertSame(mixed $expected, mixed $actual): void {
        if ($expected !== $actual) {
            throw new AssertionFailed('assertSame failed');
        }
    }

    protected function assertEquals(mixed $expected, mixed $actual): void {
        if ($expected != $actual) {
            throw new AssertionFailed('assertEquals failed');
        }
    }

    protected function assertCount(int $expected, array|Countable $haystack): void {
        if (count($haystack) !== $expected) {
            throw new AssertionFailed('assertCount failed');
        }
    }

    protected function expectException(string $class): void {
        $this->expectedException = $class;
    }

    public function takeExpectedException(): ?string {
        $e = $this->expectedException;
        $this->expectedException = null;
        return $e;
    }
}

class SampleSuiteTest extends MiniTestCase {
    public static function additionProvider(): array {
        return [
            'small' => [1, 2, 3],
            'zero' => [0, 5, 5],
        ];
    }

    public function testArithmetic(): void {
        $this->assertSame(4, 2 + 2);
        $this->assertEquals('10', 10);
        $this->assertCount(3, ['a', 'b', 'c']);
    }

    public static function providers(): array {
        return [
            'testAdditionWithProvider' => 'additionProvider',
        ];
    }

    public function testAdditionWithProvider(int $a, int $b, int $sum): void {
        $this->assertSame($sum, $a + $b);
    }

    public function testExceptionExpectation(): void {
        $this->expectException(InvalidArgumentException::class);
        throw new InvalidArgumentException('bad arg');
    }
}

$suite = new SampleSuiteTest();
$rc = new ReflectionClass($suite);
$passed = 0;
$failed = 0;

foreach ($rc->getMethods(ReflectionMethod::IS_PUBLIC) as $method) {
    $name = $method->getName();
    if (!str_starts_with($name, 'test')) {
        continue;
    }
    $datasets = [[]];
    $providers = SampleSuiteTest::providers();
    if (isset($providers[$name])) {
        $provider = $providers[$name];
        $datasets = SampleSuiteTest::$provider();
    }
    foreach ($datasets as $args) {
        try {
            $method->invokeArgs($suite, $args);
            $expected = $suite->takeExpectedException();
            if ($expected !== null) {
                $failed++;
            } else {
                $passed++;
            }
        } catch (Throwable $t) {
            $expected = $suite->takeExpectedException();
            if ($expected !== null && $t instanceof $expected) {
                $passed++;
            } else {
                $failed++;
            }
        }
    }
}

echo "OK ($passed tests, $failed failures)\n";
if ($failed !== 0 || $passed !== 4) {
    exit(1);
}
echo "PHPUNIT_SMOKE_OK\n";
