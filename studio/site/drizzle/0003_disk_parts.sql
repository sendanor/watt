CREATE TABLE `disk_parts` (
	`owner` text NOT NULL,
	`path` text NOT NULL,
	`body` text NOT NULL,
	PRIMARY KEY(`owner`, `path`)
);
