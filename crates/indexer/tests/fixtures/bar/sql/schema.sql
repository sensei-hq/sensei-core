SET ANSI_NULLS ON
GO

CREATE TABLE [dbo].[Shapes] (
    [Id] bigint NOT NULL,
    [Kind] varchar(32) NOT NULL,
    [Radius] float NOT NULL,
    [Label] varchar(128) NULL,
    CONSTRAINT [PK_Shapes] PRIMARY KEY ([Id])
)
GO

CREATE TABLE [dbo].[Discs] (
    [ShapeId] bigint NOT NULL,
    CONSTRAINT [PK_Discs] PRIMARY KEY ([ShapeId]),
    CONSTRAINT [FK_Discs_Shapes] FOREIGN KEY ([ShapeId]) REFERENCES [dbo].[Shapes] ([Id])
)
GO

CREATE VIEW [dbo].[ShapeAreas] AS
SELECT [Id], [Kind], 3.14159 * [Radius] * [Radius] AS [Area]
FROM [dbo].[Shapes]
GO

CREATE VIEW [dbo].[DiscAreas] AS
SELECT sa.[Id], sa.[Area] * 2.0 AS [Area]
FROM [dbo].[ShapeAreas] sa
JOIN [dbo].[Discs] d ON d.[ShapeId] = sa.[Id]
GO
