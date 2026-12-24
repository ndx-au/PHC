--TEST--
PHP 8.4 match expressions, backed enums, and nullsafe operator
--FILE--
<?php
enum Status: string {
    case Draft = 'draft';
    case Published = 'published';
    public function label(): string {
        return match ($this) {
            self::Draft => 'Draft Post',
            self::Published => 'Live Post',
        };
    }
}

class Holder {
    public function __construct(public ?Status $status) {}
}

$h1 = new Holder(Status::Published);
$h2 = new Holder(null);

echo $h1->status?->label() ?? 'none', "\n";
echo $h2->status?->label() ?? 'none', "\n";
echo Status::from('draft')->value, "\n";
--EXPECT--
Live Post
none
draft
