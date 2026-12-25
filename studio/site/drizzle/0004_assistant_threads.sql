CREATE TABLE `assistant_threads` (
	`owner` text NOT NULL,
	`id` text NOT NULL,
	`title` text NOT NULL,
	`revision` integer NOT NULL,
	`messages` text NOT NULL,
	`updated` integer NOT NULL,
	`attempt` text,
	`expires` integer,
	PRIMARY KEY(`owner`, `id`)
);
